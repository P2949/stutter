use std::{fs, io, path::Path};

use stutter_core::ids::Tid;

use super::{
    load::load_restore_state,
    model::{ProfileRestoreState, ProfileRestoreSummary},
    validate::{restore_priority_identity, restore_record_status},
};
use crate::{
    actions::disposition::RollbackDisposition,
    affinity::{self, RestoreRecordStatus},
};

pub fn restore_saved(path: &Path) -> anyhow::Result<ProfileRestoreSummary> {
    restore_saved_with_validation(path, |_| Ok(()))
}

pub(crate) fn restore_saved_with_validation(
    path: &Path,
    validate: impl FnOnce(&ProfileRestoreState) -> anyhow::Result<()>,
) -> anyhow::Result<ProfileRestoreSummary> {
    let mut state = load_restore_state(path)?;
    validate(&state)?;
    let (summary, errors) = restore_all(&state);

    if !errors.is_empty() {
        if !summary.left.is_empty() {
            crate::affinity::own_left_masks(state.affinity_records.iter_mut(), &summary.left);
            super::save::save_restore_state(path, &state)?;
        }
        anyhow::bail!(
            "failed to restore {} profile record(s); restore file kept at {}",
            errors.len(),
            path.display()
        );
    }

    match fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            anyhow::bail!(
                "profile state was restored but its restore file could not be retired at {}: {error}",
                path.display()
            );
        }
    }
    Ok(summary)
}

/// Settles one token's tasks, each named by id and start time: what is still as Stutter left it is put
/// back, what something else changed is left alone, and their records are dropped so no later restore
/// writes to them. Records of other tokens stay.
pub(crate) fn settle_and_forget(path: &Path, tasks: &[(Tid, Option<u64>)]) -> anyhow::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    anyhow::ensure!(
        !tasks.is_empty(),
        "the token names no task, so its records in {} cannot be told apart",
        path.display()
    );
    let owned = |tid: Tid, started: Option<u64>| tasks.contains(&(tid, started));
    let mut settled = load_restore_state(path)?;
    let mut kept = settled.clone();
    settled
        .affinity_records
        .retain(|record| owned(record.tid, record.task_starttime_ticks));
    settled
        .nice_records
        .retain(|record| owned(record.tid, record.task_starttime_ticks));
    settled
        .ionice_records
        .retain(|record| owned(record.tid, record.task_starttime_ticks));
    kept.affinity_records
        .retain(|record| !owned(record.tid, record.task_starttime_ticks));
    kept.nice_records
        .retain(|record| !owned(record.tid, record.task_starttime_ticks));
    kept.ionice_records
        .retain(|record| !owned(record.tid, record.task_starttime_ticks));
    let (summary, errors) = restore_all(&settled);
    if !summary.left.is_empty() {
        let mut whole = load_restore_state(path)?;
        crate::affinity::own_left_masks(whole.affinity_records.iter_mut(), &summary.left);
        super::save::save_restore_state(path, &whole)?;
    }
    anyhow::ensure!(
        errors.is_empty(),
        "failed to settle {} record(s); restore file kept at {}",
        errors.len(),
        path.display()
    );
    if kept.affinity_records.is_empty()
        && kept.nice_records.is_empty()
        && kept.ionice_records.is_empty()
    {
        fs::remove_file(path)?;
        return Ok(());
    }
    super::save::save_restore_state(path, &kept)
}

pub fn restore_all(state: &ProfileRestoreState) -> (ProfileRestoreSummary, Vec<anyhow::Error>) {
    restore_all_at(Path::new("/proc"), state)
}

pub(crate) fn restore_all_at(
    proc_root: &Path,
    state: &ProfileRestoreState,
) -> (ProfileRestoreSummary, Vec<anyhow::Error>) {
    restore_all_at_with_ops(
        proc_root,
        state,
        affinity::set_affinity,
        affinity::read_allowed_mask,
        |tid, nice| {
            crate::actions::nice::set_task_nice(tid.as_u32(), nice).map_err(anyhow_to_io_error)
        },
        |tid, ioprio| {
            crate::actions::ioprio::set_task_ioprio(tid.as_u32(), ioprio)
                .map_err(anyhow_to_io_error)
        },
    )
}

pub(crate) fn restore_all_at_with_ops<FA, FM, FN, FI>(
    proc_root: &Path,
    state: &ProfileRestoreState,
    mut set_affinity: FA,
    mut current_mask: FM,
    mut set_nice: FN,
    mut set_ioprio: FI,
) -> (ProfileRestoreSummary, Vec<anyhow::Error>)
where
    FA: FnMut(Tid, &crate::affinity::CpuMask) -> io::Result<()>,
    FM: FnMut(Tid) -> io::Result<crate::affinity::CpuMask>,
    FN: FnMut(Tid, i32) -> io::Result<()>,
    FI: FnMut(Tid, i32) -> io::Result<()>,
{
    let mut summary = ProfileRestoreSummary::default();
    let mut errors = Vec::new();

    // Before any mask is written, while the applied ones still identify what was inherited.
    if proc_root == Path::new("/proc") {
        crate::affinity::warn_inherited_threads(&state.affinity_records);
    }

    for record in &state.affinity_records {
        match restore_record_status(
            proc_root,
            record.tid,
            record.process_pid,
            record.process_starttime_ticks,
            record.task_starttime_ticks,
        ) {
            Ok(RestoreRecordStatus::Verified) => {}
            Ok(RestoreRecordStatus::LegacyUnverified) => {
                summary.legacy_unverified += 1;
                log::warn!(
                    "profile_restore_affinity_missing_identity tid={}; restoring by numeric TID only for legacy affinity record",
                    record.tid
                );
            }
            Ok(RestoreRecordStatus::Dead) => {
                summary.skipped_dead += 1;
                RollbackDisposition::record(|d| d.target_gone += 1);
                continue;
            }
            Ok(RestoreRecordStatus::IdentityMismatch) => {
                summary.skipped_identity_mismatch += 1;
                RollbackDisposition::record(|d| d.identity_superseded += 1);
                continue;
            }
            Err(err) => {
                summary.errors += 1;
                errors.push(err.into());
                continue;
            }
        }

        // Only restore a value Stutter still owns. A mask that is no longer the one Stutter
        // applied belongs to someone else now, and one that cannot be read is not known to be
        // Stutter's: neither is permission to write the old value back.
        match current_mask(record.tid) {
            Ok(live) if live != record.applied_mask => {
                summary.skipped_externally_changed += 1;
                RollbackDisposition::record(|d| d.superseded_externally += 1);
                log::warn!(
                    "profile_restore_affinity_externally_changed tid={} applied={} live={}; preserving the external value",
                    record.tid,
                    record.applied_mask.to_range_string(),
                    live.to_range_string()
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
                errors.push(anyhow::anyhow!(
                    "cannot establish ownership of the affinity of TID {}: {err}",
                    record.tid
                ));
                continue;
            }
        }

        let restored = set_affinity(record.tid, &record.original_mask).and_then(|()| {
            crate::affinity::read_back(record.tid, &record.original_mask, |tid| {
                let live = current_mask(tid)?;
                if live != record.original_mask {
                    summary.left.push((tid, live.clone()));
                }
                Ok(live)
            })
        });
        match restored {
            Ok(()) => {
                summary.affinity += 1;
                RollbackDisposition::record(|d| d.restored += 1);
            }
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => summary.skipped_dead += 1,
            Err(err) => {
                RollbackDisposition::record(|d| d.unresolved += 1);
                summary.errors += 1;
                errors.push(anyhow::anyhow!(
                    "failed to restore affinity for TID {}: {err}",
                    record.tid
                ));
            }
        }
    }

    for record in &state.nice_records {
        if !restore_priority_identity(
            proc_root,
            record.tid,
            record.identity_tuple(),
            &mut summary,
            &mut errors,
        ) {
            continue;
        }

        match set_nice(record.tid, record.original_nice) {
            Ok(()) => summary.nice += 1,
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => summary.skipped_dead += 1,
            Err(err) => {
                summary.errors += 1;
                errors.push(anyhow::anyhow!(
                    "failed to restore nice={} for TID {}: {err}",
                    record.original_nice,
                    record.tid
                ));
            }
        }
    }

    for record in &state.ionice_records {
        if !restore_priority_identity(
            proc_root,
            record.tid,
            record.identity_tuple(),
            &mut summary,
            &mut errors,
        ) {
            continue;
        }

        match set_ioprio(record.tid, record.original_ioprio) {
            Ok(()) => summary.ionice += 1,
            Err(err) if err.raw_os_error() == Some(libc::ESRCH) => summary.skipped_dead += 1,
            Err(err) => {
                summary.errors += 1;
                errors.push(anyhow::anyhow!(
                    "failed to restore I/O priority={} for TID {}: {err}",
                    record.original_ioprio,
                    record.tid
                ));
            }
        }
    }

    (summary, errors)
}

fn anyhow_to_io_error(err: anyhow::Error) -> io::Error {
    if let Some(io_err) = err.downcast_ref::<io::Error>() {
        if let Some(raw) = io_err.raw_os_error() {
            return io::Error::from_raw_os_error(raw);
        }
        return io::Error::new(io_err.kind(), io_err.to_string());
    }
    io::Error::other(err.to_string())
}
