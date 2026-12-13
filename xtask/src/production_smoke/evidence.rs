//! What the smoke reads back as evidence, read strictly (Audit 37 section 2): the controller's history through a cursor
//! bound to the file's identity, the fixture's placement from every one of its tasks, and the controller's outcome for
//! the fixture by exact identity. Whatever cannot be read completely is recorded as incomplete evidence, which fails the
//! run, rather than silently accepted. The gate before the first mutation also lives here.
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Mutex,
};

use serde_json::Value;

use super::{Check, status_field};

static INCOMPLETE: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Records that some evidence of this run could not be read completely.
pub(super) fn note_incomplete(reason: String) {
    if let Ok(mut incomplete) = INCOMPLETE.lock()
        && !incomplete.contains(&reason)
    {
        incomplete.push(reason);
    }
}

/// The check that every piece of evidence was read completely.
pub(super) fn completeness() -> Check {
    let incomplete = INCOMPLETE.lock().map_or_else(
        |_| vec!["the evidence state is poisoned".to_owned()],
        |incomplete| incomplete.clone(),
    );
    Check::new(
        "evidence_was_read_completely",
        incomplete.is_empty(),
        if incomplete.is_empty() {
            "history followed one file throughout, and every task's placement was read".to_owned()
        } else {
            incomplete.join("; ")
        },
    )
}

/// A file's identity (device and inode).
pub(super) fn file_identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

/// A position in one history file. A rotated, replaced or truncated file is not followed: the cursor stops and the
/// evidence is recorded as incomplete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Cursor {
    pub offset: u64,
    identity: Option<(u64, u64)>,
    broken: bool,
}

impl Cursor {
    /// At the end of the history as it is now.
    pub(super) fn at_end(path: &Path) -> Self {
        Self {
            offset: fs::metadata(path).map_or(0, |metadata| metadata.len()),
            identity: file_identity(path),
            broken: false,
        }
    }

    /// The file the cursor follows, when it existed.
    pub(super) fn identity(&self) -> Option<(u64, u64)> {
        self.identity
    }

    #[cfg(test)]
    pub(super) fn at_start(path: &Path) -> Self {
        Self {
            offset: 0,
            identity: file_identity(path),
            broken: false,
        }
    }
}

/// History lines appended since the cursor, as JSON.
pub(super) fn new_records(path: &Path, cursor: &mut Cursor) -> Vec<Value> {
    if cursor.broken {
        return Vec::new();
    }
    let Ok(mut file) = fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(metadata) = file.metadata() else {
        return Vec::new();
    };
    let identity = (metadata.dev(), metadata.ino());
    match cursor.identity {
        None => cursor.identity = Some(identity),
        Some(known) if known != identity || metadata.len() < cursor.offset => {
            cursor.broken = true;
            note_incomplete(format!(
                "the controller's history {} was rotated or replaced during a case",
                path.display()
            ));
            return Vec::new();
        }
        Some(_) => {}
    }
    if metadata.len() < cursor.offset || file.seek(SeekFrom::Start(cursor.offset)).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    // Only complete lines count; an in-flight append is read next time.
    let complete = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |at| at + 1);
    cursor.offset += complete as u64;
    String::from_utf8_lossy(&bytes[..complete])
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

/// What the controller did to the fixture: it was applied, and how that experiment ended.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Outcome {
    pub applied: bool,
    pub resolution: Option<String>,
}

/// The start time a history record gives its target process, from the target or else from the controller's focus.
fn record_start_ticks(record: &Value, pid: u32) -> Option<u64> {
    record["target"]["process_starttime_ticks"]
        .as_u64()
        .or_else(|| record["focus"]["root_starttimes"][pid.to_string()].as_u64())
}

/// Folds the records that concern the fixture, by exact identity: its pid and its start time. A record that names the
/// pid without a matching start time (a reused pid, or no start time at all) proves nothing about the fixture.
pub(super) fn fold_outcome(outcome: &mut Outcome, records: &[Value], pid: u32, start_ticks: u64) {
    for record in records {
        if record["target"]["root_pid"] != pid
            || record_start_ticks(record, pid) != Some(start_ticks)
        {
            continue;
        }
        match record["decision"]["decision"].as_str() {
            Some("candidate_applied") => outcome.applied = true,
            Some(resolved @ ("candidate_kept" | "candidate_reverted")) if outcome.applied => {
                outcome.resolution = Some(resolved.to_owned());
            }
            _ => {}
        }
    }
}

/// Every task's allowed CPU list, read under `proc_root`. A task that is listed and still exists but whose status
/// cannot be read makes the read incomplete (`None`), rather than silently shortening the list.
pub(super) fn allowed_lists_at(proc_root: &Path, pid: u32) -> Option<Vec<String>> {
    let tasks = proc_root.join(pid.to_string()).join("task");
    let Ok(entries) = fs::read_dir(&tasks) else {
        // The process is gone: it has no placement to read.
        return Some(Vec::new());
    };
    let mut lists = Vec::new();
    for entry in entries.flatten() {
        match fs::read_to_string(entry.path().join("status")) {
            Ok(status) => lists.push(status_field(&status, "Cpus_allowed_list")?),
            // A task that exited between the listing and the read is not missing evidence.
            Err(_) if !entry.path().exists() => {}
            Err(_) => return None,
        }
    }
    Some(lists)
}

/// Whether the placement read after a restore is the original one. A task of the fixture may exit while the
/// controller is down, so the list may be shorter; every task that remains must still carry one of the original
/// values (each value used at most as often as it was recorded), and a placement that read as empty proves nothing.
pub(super) fn placement_restored(original: &[String], after: &[String]) -> bool {
    let mut unused: Vec<&String> = original.iter().collect();
    !after.is_empty()
        && after.len() <= original.len()
        && after.iter().all(|value| {
            unused
                .iter()
                .position(|candidate| *candidate == value)
                .map(|index| unused.swap_remove(index))
                .is_some()
        })
}

/// Whether a read-back placement differs from the original in a way a physical change explains: some task now carries a value
/// the original did not. A task that merely exited (a shorter list) or a process that is gone (empty) is not a change.
pub(super) fn placement_changed(original: &[String], after: &[String]) -> bool {
    !after.is_empty() && !placement_restored(original, after)
}

/// The fixture's placement from `/proc`; an incomplete read is recorded and reads as empty.
pub(super) fn allowed_lists(pid: u32) -> Vec<String> {
    allowed_lists_at(Path::new("/proc"), pid).unwrap_or_else(|| {
        note_incomplete(format!(
            "a task of pid {pid} could not be read back: its placement is unknown"
        ));
        Vec::new()
    })
}

/// The reason no mutation case may start, if there is one (Audit 37 section 2): every unit and fence check passed, and
/// the root ledger is readable with nothing outstanding. An unreadable ledger is a refusal, not a recorded failure.
pub(super) fn pre_mutation_refusal(
    checks: &[Check],
    ledger: &anyhow::Result<(usize, usize)>,
) -> Option<String> {
    let failed: Vec<&str> = checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| check.name.as_str())
        .collect();
    if !failed.is_empty() {
        return Some(format!(
            "the running services are not the build under test, or its fence is not acknowledged ({})",
            failed.join(", ")
        ));
    }
    match ledger {
        Err(error) => Some(format!("the root token ledger cannot be read: {error:#}")),
        Ok((0, _)) => None,
        Ok((outstanding, entries)) => Some(format!(
            "{outstanding} of {entries} root ledger tokens are outstanding: an earlier mutation is unresolved"
        )),
    }
}
