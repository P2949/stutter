//! The resident runtime's archivers for the two durable accounts of an action that are not the gate's: the controller's
//! own journal and the privileged worker's research export. Both are copied (never edited) beside the action study that
//! the records belong to, in the formats `controller_provenance` and `worker_provenance` join to the gate's receipts.
//!
//! * The controller journal holds only its latest record and replaces it on every transition, so it cannot be read back
//!   later. A read-only tap on its durable writes (`set_journal_tap`) keeps the last record seen for each transaction
//!   as it is written; the tap cannot change or veto a write.
//! * The worker's research export is an append-only, hash-chained JSON-lines file in the worker's runtime directory
//!   (`daemon::privilege::research_export`). Its lines are read whole: a line that cannot be parsed is an error, never
//!   skipped (only an unterminated last line, a write in progress, is set aside), and what is kept is the contiguous run
//!   of the chain that covers the study's attempts, so the replay can tell a complete history from a gap.

use std::{
    path::Path,
    sync::{Arc, Mutex},
};

use super::child_verify::AttemptProcess;
use crate::autotune::controller_journal::{ControllerJournalRecord, set_journal_tap};

/// The most transactions kept (the oldest are dropped first).
const MAX_RECORDS: usize = 4_096;
/// The export is read whole up to this many bytes; a larger file cannot be shown complete and is refused.
const MAX_EXPORT_BYTES: u64 = 64 * 1024 * 1024;
/// The worker's clock and the attempts' are both wall clocks read at different moments.
const SLACK_SECONDS: u64 = 5;

/// The controller's records, shared between the journal tap and the study that archives them.
pub type SharedJournalArchive = Arc<Mutex<JournalArchive>>;

#[derive(Debug, Default)]
pub struct JournalArchive {
    records: Vec<ControllerJournalRecord>,
    /// The target of each transaction dropped to make room, oldest first.
    evicted: std::collections::VecDeque<Option<String>>,
    /// Evictions were themselves forgotten: any study may be missing records.
    evictions_forgotten: bool,
}

impl JournalArchive {
    /// A record the journal just wrote, kept in order after the transaction's earlier states (an identical rewrite is
    /// not another state). When full, the oldest transaction goes whole, so no transaction is ever kept in part.
    pub fn record(&mut self, record: &ControllerJournalRecord) {
        let Some(id) = record.experiment_id.as_ref() else {
            return;
        };
        let previous = self
            .records
            .iter()
            .rev()
            .find(|known| known.experiment_id.as_ref() == Some(id));
        if previous == Some(record) {
            return;
        }
        while self.records.len() >= MAX_RECORDS {
            let oldest = self.records[0].experiment_id.clone();
            if self.evicted.len() >= MAX_RECORDS {
                self.evicted.pop_front();
                self.evictions_forgotten = true;
            }
            self.evicted
                .push_back(self.records[0].target_identity.clone());
            self.records.retain(|known| known.experiment_id != oldest);
        }
        self.records.push(record.clone());
    }

    /// The transactions on one of these processes (the target identity names its pid and start time).
    pub fn for_processes(&self, processes: &[AttemptProcess]) -> Vec<ControllerJournalRecord> {
        self.records
            .iter()
            .filter(|record| names_one(record.target_identity.as_deref(), processes))
            .cloned()
            .collect()
    }

    /// How many of these processes' transactions were dropped: more than zero means what `for_processes` gives is not
    /// their whole history. A dropped transaction that named no target, or evictions no longer remembered, count too.
    pub fn evicted_for(&self, processes: &[AttemptProcess]) -> u64 {
        let theirs = self
            .evicted
            .iter()
            .filter(|target| target.is_none() || names_one(target.as_deref(), processes))
            .count() as u64;
        theirs + u64::from(self.evictions_forgotten)
    }
}

/// Whether a target identity is one of these processes.
fn names_one(identity: Option<&str>, processes: &[AttemptProcess]) -> bool {
    identity.is_some_and(|identity| {
        processes.iter().any(|process| {
            let prefix = format!(
                "pid:{}:starttime:{}",
                process.pid.as_u32(),
                process.start_ticks
            );
            identity == prefix || identity.starts_with(&format!("{prefix}:"))
        })
    })
}

/// Keep every record the controller journal durably writes from now on in `archive`.
pub fn install_journal_tap(archive: &SharedJournalArchive) {
    let archive = archive.clone();
    set_journal_tap(Some(Arc::new(move |record| {
        if let Ok(mut archive) = archive.lock() {
            archive.record(record);
        }
    })));
}

/// The worker's research export: in the worker's runtime directory (the socket's own directory), which the controller
/// can traverse and the worker alone can write. The root-private home and the worker's full audit stay private. A
/// worker with no socket directory has no export, and the empty path reads as unavailable.
pub fn worker_export_path(worker_socket: Option<&Path>) -> std::path::PathBuf {
    worker_socket
        .and_then(Path::parent)
        .map(|dir| dir.join(crate::daemon::privilege::research_export::FILE))
        .unwrap_or_default()
}

/// Whether the worker's export can be read by this process at all (`Err` carries why not).
pub fn worker_audit_readable(path: &Path) -> Result<(), std::io::ErrorKind> {
    std::fs::File::open(path)
        .map(|_| ())
        .map_err(|error| error.kind())
}

/// The export's rotated and current files as one moment's pair: the current one is opened first, and the pair is opened
/// again if the worker rotated meanwhile (the current file's name then names another file).
fn open_pair(
    current: &Path,
    previous: &Path,
) -> Result<(Option<std::fs::File>, Option<std::fs::File>), &'static str> {
    use std::os::unix::fs::MetadataExt;
    let open = |path: &Path| match std::fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("WorkerTransactionsUnreadable"),
    };
    let identity = |meta: std::io::Result<std::fs::Metadata>| meta.ok().map(|m| (m.dev(), m.ino()));
    for _ in 0..3 {
        let now = open(current)?;
        let rotated = open(previous)?;
        let held = now.as_ref().and_then(|file| identity(file.metadata()));
        if identity(std::fs::metadata(current)) == held {
            return Ok((rotated, now));
        }
    }
    Err("WorkerTransactionExportRotating")
}

/// Every record of the export, the rotated file first. A missing file has none; one that cannot be read whole, or any
/// line of it that is not a record, is an error rather than a silent gap.
pub fn export_records(path: &Path) -> Result<Vec<serde_json::Value>, &'static str> {
    use std::io::Read;
    // The rotated file first, then the current one: the chain runs through both. Both are opened before either is read,
    // so a rotation by the worker meanwhile cannot take the records between them out of the read.
    let read = |file: Option<std::fs::File>| -> Result<Option<Vec<u8>>, &'static str> {
        let Some(file) = file else {
            return Ok(None);
        };
        let mut bytes = Vec::new();
        file.take(MAX_EXPORT_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "WorkerTransactionsUnreadable")?;
        if bytes.len() as u64 > MAX_EXPORT_BYTES {
            return Err("WorkerTransactionsTooLarge");
        }
        Ok(Some(bytes))
    };
    let (previous, current) = open_pair(
        path,
        &crate::daemon::privilege::research_export::previous_of(path),
    )?;
    let (previous, current) = (read(previous)?, read(current)?);
    if previous.is_none() && current.is_none() {
        return Ok(Vec::new());
    }
    let mut bytes = previous.unwrap_or_default();
    bytes.extend(current.unwrap_or_default());
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    // An unterminated last line is a write in progress, not a record; every other line must be one.
    if !bytes.ends_with(b"\n") {
        lines.pop();
    }
    let mut records = Vec::new();
    for line in lines.into_iter().filter(|line| !line.is_empty()) {
        records.push(
            serde_json::from_slice::<serde_json::Value>(line)
                .map_err(|_| "WorkerTransactionsUnreadable")?,
        );
    }
    Ok(records)
}

/// The contiguous run of the worker's export over the study's attempts: every record from the first to the last stamped
/// inside them, whatever its action, so the chain can be checked through and an apply of another action family before or
/// after this one's own transactions is in the run the replay judges.
pub fn worker_transactions_for(
    path: &Path,
    processes: &[AttemptProcess],
) -> Result<Vec<serde_json::Value>, &'static str> {
    let (Some(from), Some(to)) = (
        processes.iter().map(|p| p.started_unix).min(),
        processes.iter().map(|p| p.completed_unix).max(),
    ) else {
        return Ok(Vec::new());
    };
    let (from, to) = (
        from.saturating_sub(SLACK_SECONDS),
        to.saturating_add(SLACK_SECONDS),
    );
    let records = export_records(path)?;
    let seconds_of = |record: &serde_json::Value| {
        record["unix_nanos"]
            .as_str()
            .and_then(|nanos| nanos.parse::<u128>().ok())
            .map_or(u64::MAX, |nanos| {
                u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX)
            })
    };
    // History rotated away from before the study means events inside it may be gone: refused, not treated as absent.
    if records
        .first()
        .is_some_and(|record| record["seq"].as_u64() != Some(1) && seconds_of(record) > from)
    {
        return Err("WorkerTransactionHistoryRotatedAway");
    }
    let covered = |record: &serde_json::Value| (from..=to).contains(&seconds_of(record));
    let first = records.iter().position(covered);
    let last = records.iter().rposition(covered);
    Ok(match (first, last) {
        (Some(first), Some(last)) => records[first..=last].to_vec(),
        _ => Vec::new(),
    })
}

/// Where the export stood when a study began, and where the study's copy of it ends.
#[path = "export_cursor.rs"]
pub(crate) mod cursor;

/// The tap is process-wide, so tests that install it take turns.
#[cfg(test)]
pub(crate) static TAP_TEST_LOCK: Mutex<()> = Mutex::new(());

#[cfg(test)]
#[path = "evidence_archive_tests.rs"]
mod tests;
