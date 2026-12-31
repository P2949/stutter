use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};
use stutter_core::ids::{Pid, Tid};

use super::{CpuMask, syscall::set_affinity};
use crate::actions::disposition::RollbackDisposition;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AffinityRecord {
    pub tid: Tid,
    #[serde(default)]
    pub process_pid: Option<Pid>,
    #[serde(default)]
    pub process_starttime_ticks: Option<u64>,
    #[serde(default)]
    pub task_starttime_ticks: Option<u64>,
    pub original_mask: CpuMask,
    pub applied_mask: CpuMask,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RestoreState {
    pub schema_version: u32,
    pub records: Vec<AffinityRecord>,
}

#[cfg(test)]
pub(super) const RESTORE_SCHEMA_VERSION: u32 = 3;

#[derive(Debug, Default, Eq, PartialEq)]
pub struct RestoreSummary {
    pub restored: usize,
    pub skipped_dead: usize,
    pub skipped_identity_mismatch: usize,
    pub skipped_externally_changed: usize,
    pub legacy_unverified: usize,
    pub errors: usize,
    /// What each write that did not read back left the task with: the record now owns that mask.
    pub left: Vec<(Tid, crate::affinity::CpuMask)>,
}

/// Makes each record own what a write that did not take left behind. Without this a retry would take the leftover
/// for another's change, leave it and report the task settled.
pub(crate) fn own_left_masks<'a>(
    records: impl Iterator<Item = &'a mut AffinityRecord>,
    left: &[(Tid, crate::affinity::CpuMask)],
) {
    for record in records {
        if let Some((_, mask)) = left.iter().find(|(tid, _)| *tid == record.tid) {
            record.applied_mask = mask.clone();
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RestoreRecordStatus {
    Verified,
    LegacyUnverified,
    Dead,
    IdentityMismatch,
}

/// Threads of the recorded processes that no record covers yet carry an applied mask: created while the change was in
/// force, they inherited it. They are reported, never written: there is no record that they are Stutter's to change.
pub(crate) fn inherited_threads(
    proc_root: &Path,
    records: &[AffinityRecord],
    live_mask: impl Fn(Tid) -> Option<CpuMask>,
) -> Vec<Tid> {
    let processes: std::collections::BTreeSet<_> = records
        .iter()
        .filter_map(|record| Some((record.process_pid?, record.process_starttime_ticks?)))
        .collect();
    let mut left = Vec::new();
    for (pid, started) in processes {
        let process = proc_root.join(pid.to_string());
        // A reused pid is another process: its threads inherited nothing from this change.
        if stat_starttime_at(&process.join("stat")).ok().flatten() != Some(started) {
            continue;
        }
        let own = || {
            records
                .iter()
                .filter(|record| record.process_pid == Some(pid))
        };
        let Ok(tasks) = std::fs::read_dir(process.join("task")) else {
            continue;
        };
        for task in tasks.flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|name| name.parse().ok()) else {
                continue;
            };
            let tid = Tid::new(tid);
            if records.iter().any(|record| record.tid == tid) {
                continue;
            }
            // A mask that some recorded thread had before the change is no sign of the change.
            if live_mask(tid).is_some_and(|mask| {
                own().any(|record| record.applied_mask == mask)
                    && !own().any(|record| record.original_mask == mask)
            }) {
                left.push(tid);
            }
        }
    }
    left.sort_unstable();
    left
}

/// Says which threads a restore leaves narrowed.
pub(crate) fn warn_inherited_threads(records: &[AffinityRecord]) {
    let left = inherited_threads(Path::new("/proc"), records, |tid| {
        super::syscall::read_allowed_mask(tid).ok()
    });
    if !left.is_empty() {
        log::warn!(
            "restore_inherited_affinity_left tids={left:?}; created while the change was in force and not restored"
        );
    }
}

pub fn restore_all(records: &[AffinityRecord]) -> (RestoreSummary, Vec<anyhow::Error>) {
    restore_all_at(Path::new("/proc"), records)
}

fn restore_all_at(
    proc_root: &Path,
    records: &[AffinityRecord],
) -> (RestoreSummary, Vec<anyhow::Error>) {
    let mut summary = RestoreSummary::default();
    let mut errors = Vec::new();
    if proc_root == Path::new("/proc") {
        // Before any mask is written, while the applied ones still identify what was inherited.
        warn_inherited_threads(records);
    }

    for record in records {
        match restore_record_status_at(proc_root, record) {
            Ok(RestoreRecordStatus::Verified) => {}
            Ok(RestoreRecordStatus::LegacyUnverified) => {
                summary.legacy_unverified += 1;
                log::warn!(
                    "restore_record_missing_identity tid={}; restoring by numeric TID only for legacy restore file",
                    record.tid
                );
            }
            Ok(RestoreRecordStatus::Dead) => {
                summary.skipped_dead += 1;
                continue;
            }
            Ok(RestoreRecordStatus::IdentityMismatch) => {
                summary.skipped_identity_mismatch += 1;
                log::warn!(
                    "restore_record_identity_mismatch tid={}; skipping affinity restore to avoid TID reuse damage",
                    record.tid
                );
                continue;
            }
            Err(err) => {
                summary.errors += 1;
                errors.push(err.into());
                continue;
            }
        }

        // Never write back over a value someone else set after Stutter applied its own, nor over
        // one whose owner cannot be established.
        if proc_root == Path::new("/proc") {
            match super::syscall::read_allowed_mask(record.tid) {
                Ok(live) if live != record.applied_mask => {
                    summary.skipped_externally_changed += 1;
                    RollbackDisposition::record(|d| d.superseded_externally += 1);
                    log::warn!(
                        "restore_record_externally_changed tid={}; preserving the external affinity",
                        record.tid
                    );
                    continue;
                }
                Ok(_) => {}
                Err(err) if err.raw_os_error() == Some(libc::ESRCH) => {
                    summary.skipped_dead += 1;
                    RollbackDisposition::record(|d| d.target_gone += 1);
                    continue;
                }
                Err(err) => {
                    summary.errors += 1;
                    RollbackDisposition::record(|d| d.unresolved += 1);
                    errors.push(affinity_set_error(record.tid, err));
                    continue;
                }
            }
        }

        let restored = set_affinity(record.tid, &record.original_mask).and_then(|()| {
            read_back(record.tid, &record.original_mask, |tid| {
                let live = super::syscall::read_allowed_mask(tid)?;
                if live != record.original_mask {
                    summary.left.push((tid, live.clone()));
                }
                Ok(live)
            })
        });
        match restored {
            Ok(()) => {
                summary.restored += 1;
                RollbackDisposition::record(|d| d.restored += 1);
            }
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => {
                summary.skipped_dead += 1;
            }
            Err(err) => {
                RollbackDisposition::record(|d| d.unresolved += 1);
                summary.errors += 1;
                errors.push(affinity_set_error(record.tid, err));
            }
        }
    }

    (summary, errors)
}

/// A write the kernel accepts may still leave another mask: a cpuset narrows it without an error. Nothing is
/// restored until the task's mask reads as the original. A task gone by then reads as `ESRCH`.
pub(crate) fn read_back(
    tid: Tid,
    original: &crate::affinity::CpuMask,
    mut current: impl FnMut(Tid) -> io::Result<crate::affinity::CpuMask>,
) -> io::Result<()> {
    let live = current(tid)?;
    if live == *original {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "the mask reads {} after writing {}",
        live.to_range_string(),
        original.to_range_string()
    )))
}

pub(super) fn restore_record_status_at(
    proc_root: &Path,
    record: &AffinityRecord,
) -> io::Result<RestoreRecordStatus> {
    restore_identity_status_at(
        proc_root,
        record.tid,
        record.process_pid,
        record.process_starttime_ticks,
        record.task_starttime_ticks,
    )
}

pub(crate) fn restore_identity_status_at(
    proc_root: &Path,
    tid: Tid,
    process_pid: Option<Pid>,
    process_starttime_ticks: Option<u64>,
    task_starttime_ticks: Option<u64>,
) -> io::Result<RestoreRecordStatus> {
    if process_pid.is_none() && process_starttime_ticks.is_none() && task_starttime_ticks.is_none()
    {
        return Ok(RestoreRecordStatus::LegacyUnverified);
    }

    let (Some(process_pid), Some(process_starttime_ticks), Some(task_starttime_ticks)) =
        (process_pid, process_starttime_ticks, task_starttime_ticks)
    else {
        return Ok(RestoreRecordStatus::IdentityMismatch);
    };

    let process_stat_path = proc_root.join(process_pid.to_string()).join("stat");
    let process_starttime = match stat_starttime_at(&process_stat_path) {
        Ok(starttime) => starttime,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(RestoreRecordStatus::Dead),
        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!(
                    "failed to read process identity for TID {} via {}: {err}",
                    tid,
                    process_stat_path.display()
                ),
            ));
        }
    };
    if process_starttime != Some(process_starttime_ticks) {
        return Ok(RestoreRecordStatus::IdentityMismatch);
    }

    let task_stat_path = proc_root
        .join(process_pid.to_string())
        .join("task")
        .join(tid.to_string())
        .join("stat");
    let task_starttime = match stat_starttime_at(&task_stat_path) {
        Ok(starttime) => starttime,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(RestoreRecordStatus::Dead),
        Err(err) => {
            return Err(io::Error::new(
                err.kind(),
                format!(
                    "failed to read task identity for TID {} via {}: {err}",
                    tid,
                    task_stat_path.display()
                ),
            ));
        }
    };
    if task_starttime != Some(task_starttime_ticks) {
        return Ok(RestoreRecordStatus::IdentityMismatch);
    }

    Ok(RestoreRecordStatus::Verified)
}

#[cfg(test)]
impl AffinityRecord {
    pub(super) fn has_identity(&self) -> bool {
        self.process_pid.is_some()
            || self.process_starttime_ticks.is_some()
            || self.task_starttime_ticks.is_some()
    }
}

fn stat_starttime_at(path: &Path) -> io::Result<Option<u64>> {
    let stat = fs::read_to_string(path)?;
    Ok(crate::process_tree::parse_proc_stat_starttime(&stat))
}

fn affinity_set_error(tid: Tid, err: io::Error) -> anyhow::Error {
    anyhow::anyhow!("failed to set CPU affinity for TID {tid}: {err}")
}
