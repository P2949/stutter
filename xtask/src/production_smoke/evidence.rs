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

/// Whether nothing read so far was incomplete.
pub(super) fn is_complete() -> bool {
    INCOMPLETE
        .lock()
        .is_ok_and(|incomplete| incomplete.is_empty())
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
    // A complete line that is not a record is a parse failure, not a shorter history: the evidence
    // is then incomplete and the smoke cannot pass on it.
    let mut malformed = 0_u64;
    let records = String::from_utf8_lossy(&bytes[..complete])
        .lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| {
            let parsed = serde_json::from_str(line).ok();
            malformed += u64::from(parsed.is_none());
            parsed
        })
        .collect();
    if malformed > 0 {
        note_incomplete(format!(
            "the controller's history {} holds {malformed} malformed record(s)",
            path.display()
        ));
    }
    records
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

/// One task of the fixture by exact identity: its thread id and the start time of that incarnation (a reused thread id
/// is a different task), and the CPU list the kernel allows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TaskPlacement {
    pub tid: u32,
    pub started: u64,
    pub allowed: String,
}

/// The start time (field 22) of a task's `stat`; the command name may hold spaces and parentheses, so it is skipped past
/// its last closing parenthesis.
fn task_start_ticks(stat: &str) -> Option<u64> {
    let after = stat.get(stat.rfind(')')? + 1..)?;
    after.split_whitespace().nth(19)?.parse().ok()
}

/// Every task's identity and allowed CPU list, read under `proc_root`. A task that is listed and still exists but whose
/// status or stat cannot be read makes the read incomplete (`None`), rather than silently shortening the list.
pub(super) fn allowed_lists_at(proc_root: &Path, pid: u32) -> Option<Vec<TaskPlacement>> {
    let tasks = proc_root.join(pid.to_string()).join("task");
    let Ok(entries) = fs::read_dir(&tasks) else {
        // The process is gone: it has no placement to read.
        return Some(Vec::new());
    };
    let mut lists = Vec::new();
    for entry in entries.flatten() {
        let Some(tid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let read = |name: &str| fs::read_to_string(entry.path().join(name));
        match (read("status"), read("stat")) {
            (Ok(status), Ok(stat)) => lists.push(TaskPlacement {
                tid,
                started: task_start_ticks(&stat)?,
                allowed: status_field(&status, "Cpus_allowed_list")?,
            }),
            // A task that exited between the listing and the read is not missing evidence.
            _ if !entry.path().exists() => {}
            _ => return None,
        }
    }
    Some(lists)
}

/// The tasks of `after` that are the very tasks of `original` (same thread id and incarnation), with the CPU list each had
/// originally. A task that is new, or that reuses a thread id with another start time, is not one of them.
fn surviving<'a>(
    original: &'a [TaskPlacement],
    after: &'a [TaskPlacement],
) -> Vec<(&'a TaskPlacement, &'a TaskPlacement)> {
    after
        .iter()
        .filter_map(|now| {
            original
                .iter()
                .find(|then| then.tid == now.tid && then.started == now.started)
                .map(|then| (then, now))
        })
        .collect()
}

/// Whether the placement read after a restore is the original one, task by task: at least one of the original tasks
/// still exists as the same incarnation, and every one that does carries the CPU list it started with. A task that
/// exited, or one that started since, proves nothing either way; a placement that read as empty proves nothing.
pub(super) fn placement_restored(original: &[TaskPlacement], after: &[TaskPlacement]) -> bool {
    let kept = surviving(original, after);
    !kept.is_empty() && kept.iter().all(|(then, now)| then.allowed == now.allowed)
}

/// The tasks present after that are no incarnation of an original one: started since the mutation. They are neither a
/// restore nor a failure, but the case reports them so they are never silently dropped from the record.
pub(super) fn new_tasks(original: &[TaskPlacement], after: &[TaskPlacement]) -> Vec<TaskPlacement> {
    after
        .iter()
        .filter(|now| {
            !original
                .iter()
                .any(|then| then.tid == now.tid && then.started == now.started)
        })
        .cloned()
        .collect()
}
/// Whether a read-back placement differs from the original in a way a physical change explains: some original task, as
/// the same incarnation, now carries another CPU list. A task that merely exited, a process that is gone (empty), or a
/// task that began later is not a change.
pub(super) fn placement_changed(original: &[TaskPlacement], after: &[TaskPlacement]) -> bool {
    surviving(original, after)
        .iter()
        .any(|(then, now)| then.allowed != now.allowed)
}

/// The threads, by id and start time, whose CPU list differs from the original.
pub(super) fn moved_tasks(original: &[TaskPlacement], after: &[TaskPlacement]) -> Vec<(u32, u64)> {
    surviving(original, after)
        .iter()
        .filter(|(then, now)| then.allowed != now.allowed)
        .map(|(_, now)| (now.tid, now.started))
        .collect()
}

/// The fixture's placement from `/proc`; an incomplete read is recorded and reads as empty.
pub(super) fn allowed_lists(pid: u32) -> Vec<TaskPlacement> {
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
