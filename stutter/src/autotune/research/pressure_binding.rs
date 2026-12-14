//! The control's record bound to the study it came from. A record that only agrees with itself proves nothing about
//! the campaign: here its populations are cut again from the child's own archived epochs of the very game process, its
//! action receipt must be one the child sealed, its worker records must be the child's archived run, and the process
//! must be one of the child's completed attempts.

use std::fs::File;

use serde_json::Value;

use super::pressure_evidence::{Population, PressureControlEvidence};
use crate::autotune::research::{
    action_epochs::{Epoch, population},
    child_verify_rules::processes_of,
    report_store::{read_evidence, read_private_bounded},
    resident_observer::{
        WINDOWS_FILE, archive,
        guard_events::{self, GuardEvent},
    },
};

const WHY: &str = "PressureControlNotFromTheStudy";

fn read_array(study: &File, name: &str, uid: u32) -> Result<Vec<Value>, &'static str> {
    let max = crate::autotune::research::controller_provenance::MAX_BYTES;
    read_private_bounded(study, name, uid, max)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(WHY)
}

fn same_population(epochs: &[Epoch], claimed: &Population) -> bool {
    population(epochs, claimed.start_unix, claimed.end_unix).is_some_and(
        |(histogram, max_ns, _)| histogram == claimed.histogram && max_ns == claimed.max_ns,
    )
}

/// The observer's own readings, taken apart from the session that ran the load, show every worker inside the loaded
/// stretch at least twice, confined to its CPU and consuming CPU time.
fn observed_competing(
    study: &File,
    uid: u32,
    evidence: &PressureControlEvidence,
    attempt: u32,
) -> Result<(), &'static str> {
    const UNSEEN: &str = "PressureLoadNotSeenByTheObserver";
    // Only this attempt's entries are kept, one entry decoded at a time.
    let mut events: Vec<GuardEvent> = Vec::new();
    // What the attempt's entries weigh as stored; more than the archive reader's own retention bound is not held.
    let mut kept_bytes = 0_u64;
    archive::for_each_chunk(
        study,
        guard_events::FILE,
        uid,
        archive::MAX_ARCHIVE_BYTES,
        |_, entry| {
            if entry["attempt"].as_u64() == Some(u64::from(attempt)) {
                kept_bytes = kept_bytes.saturating_add(entry.to_string().len() as u64);
                anyhow::ensure!(
                    kept_bytes <= archive::MAX_RETAINED_BYTES,
                    "the attempt's guard events exceed the retention bound"
                );
                events.extend(guard_events::decode_events(&entry).into_iter().flatten());
            }
            Ok(())
        },
    )
    .map_err(|_| UNSEEN)?;
    let (from, to) = (evidence.loaded.start_unix, evidence.loaded.end_unix);
    for worker in &evidence.load.processes {
        let cpu = worker.assigned_cpu.ok_or(UNSEEN)?.to_string();
        let seen: Vec<(u64, &str)> = events
            .iter()
            .filter_map(|event| match event {
                GuardEvent::Load {
                    at,
                    pid,
                    start_ticks,
                    cpu_ticks,
                    cpus_allowed,
                    cgroup,
                } if *pid == worker.pid.as_u32()
                    && *start_ticks == worker.start_ticks
                    && (from..=to).contains(at)
                    // The observer itself saw this very process inside the load's own cgroup, not only the record saying so.
                    && !cgroup.is_empty()
                    && *cgroup == worker.cgroup =>
                {
                    Some((*cpu_ticks, cpus_allowed.as_str()))
                }
                _ => None,
            })
            .collect();
        let consumed = seen
            .first()
            .zip(seen.last())
            .is_some_and(|(a, b)| b.0 > a.0);
        if seen.len() < 2 || !consumed || seen.iter().any(|(_, allowed)| *allowed != cpu) {
            return Err(UNSEEN);
        }
    }
    Ok(())
}

/// Why the record does not come from `study`'s own sealed files, or `Ok`.
pub fn bound_to_study(
    study: &File,
    uid: u32,
    evidence: &PressureControlEvidence,
) -> Result<(), &'static str> {
    let receipt = &evidence.action.receipt;
    let (Some(pid), Some(start_ticks), Some(owner)) = (
        receipt["pid"].as_u64(),
        receipt["start_ticks"].as_u64(),
        receipt["uid"].as_u64(),
    ) else {
        return Err(WHY);
    };
    let attempts = crate::syscall::openat_dir_nofollow(std::os::fd::AsFd::as_fd(study), "evidence")
        .map(File::from)
        .map_err(|_| WHY)?;
    let attempts = read_evidence(&attempts, uid).map_err(|_| WHY)?;
    let attempt = processes_of(&attempts)
        .into_iter()
        .find(|process| {
            u64::from(process.pid.as_u32()) == pid
                && process.start_ticks == start_ticks
                && u64::from(process.uid) == owner
        })
        .ok_or(WHY)?;
    // The baseline, the load and its end all belong to that one attempt.
    if evidence.baseline.start_unix < attempt.started_unix
        || evidence.load.started_unix < attempt.started_unix
        || evidence.load.stopped_unix > attempt.completed_unix
        || evidence.loaded.end_unix > attempt.completed_unix
    {
        return Err(WHY);
    }
    if !read_array(study, "action-receipts.json", uid)?.contains(receipt) {
        return Err(WHY);
    }
    let worker = read_array(
        study,
        crate::autotune::research::worker_provenance::FILE,
        uid,
    )?;
    if worker != evidence.action.worker_transactions {
        return Err(WHY);
    }
    observed_competing(study, uid, evidence, attempt.slot)?;
    // The first window that is this attempt's, kept alone; the archive is walked one window at a time.
    let mut found: Option<Value> = None;
    archive::for_each_chunk(
        study,
        WINDOWS_FILE,
        uid,
        archive::MAX_ARCHIVE_BYTES,
        |_, window| {
            if found.is_none()
                && window["attempt"].as_u64() == Some(u64::from(attempt.slot))
                && window["pid"].as_u64() == Some(pid)
                && window["start_ticks"].as_u64() == Some(start_ticks)
                && window["uid"].as_u64() == Some(owner)
            {
                found = Some(window);
            }
            Ok(())
        },
    )
    .map_err(|_| WHY)?;
    let window = found.as_ref().ok_or(WHY)?;
    // A window that lost or discarded intervals, or saw another process under the game's number, is not the population.
    if window["lost_events"].as_u64() != Some(0)
        || window["invalid_intervals"].as_u64() != Some(0)
        || window["target_changed"] != false
        || window["epochs_truncated"] != false
    {
        return Err(WHY);
    }
    let epochs: Vec<Epoch> = serde_json::from_value(window["epochs"].clone()).map_err(|_| WHY)?;
    if !same_population(&epochs, &evidence.baseline) || !same_population(&epochs, &evidence.loaded)
    {
        return Err(WHY);
    }
    Ok(())
}
