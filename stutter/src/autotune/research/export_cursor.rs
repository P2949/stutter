//! Where the worker's export stood when a study began and where the study's copy of it ends. A copy chosen only by the
//! attempts' times says nothing about what lies just outside them; one that chains from the start cursor and finishes at
//! the end cursor is everything the worker wrote in between.

use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::daemon::privilege::research_export::GENESIS;

/// The cursor written beside an action study before its first attempt, and the one written with its copy.
pub const START_FILE: &str = "worker-export-start.json";
pub const END_FILE: &str = "worker-export-end.json";

/// One record of the export, by its place in the chain.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExportCursor {
    pub seq: u64,
    pub hash: String,
}

impl ExportCursor {
    /// The cursor of an export that holds nothing yet.
    pub fn genesis() -> Self {
        Self {
            seq: 0,
            hash: GENESIS.to_owned(),
        }
    }

    fn of(record: &Value) -> Option<Self> {
        Some(Self {
            seq: record["seq"].as_u64()?,
            hash: record["hash"].as_str()?.to_owned(),
        })
    }
}

/// Where the export at `path` stands now.
pub fn current(path: &Path) -> Result<ExportCursor, &'static str> {
    match super::export_records(path)?.last() {
        None => Ok(ExportCursor::genesis()),
        Some(last) => ExportCursor::of(last).ok_or("WorkerTransactionsUnreadable"),
    }
}

/// Every record written after `start`, with the cursor of the last one (`start` itself when there is none). An export
/// that no longer reaches back to the record following `start` is refused.
pub fn since(
    path: &Path,
    start: &ExportCursor,
) -> Result<(Vec<Value>, ExportCursor), &'static str> {
    let mut records = super::export_records(path)?;
    records.retain(|record| record["seq"].as_u64().is_none_or(|seq| seq > start.seq));
    check(&records, start, None)?;
    let end = match records.last() {
        None => start.clone(),
        Some(last) => ExportCursor::of(last).ok_or("WorkerTransactionsUnreadable")?,
    };
    Ok((records, end))
}

/// Whether `records` begins right after `start` and, when an end is given, finishes at it.
pub fn check(
    records: &[Value],
    start: &ExportCursor,
    end: Option<&ExportCursor>,
) -> Result<(), &'static str> {
    if let Some(first) = records.first()
        && (first["seq"].as_u64() != start.seq.checked_add(1)
            || first["prev"].as_str() != Some(start.hash.as_str()))
    {
        return Err("WorkerTransactionsDoNotStartAtTheCursor");
    }
    if let Some(end) = end {
        let last = match records.last() {
            None => Some(start.clone()),
            Some(last) => ExportCursor::of(last),
        };
        if last.as_ref() != Some(end) {
            return Err("WorkerTransactionsDoNotEndAtTheCursor");
        }
    }
    Ok(())
}

/// What the replay holds a study's copy to: with a start cursor beside the study, the copy must chain from it and finish
/// at the end cursor written with it. A study with no start cursor claims nothing about what lies outside its copy.
pub fn replayed(start: Option<&[u8]>, end: Option<&[u8]>, copy: &[u8]) -> Result<(), &'static str> {
    let Some(start) = start else {
        return Ok(());
    };
    let parse = |bytes: &[u8]| {
        serde_json::from_slice::<ExportCursor>(bytes).map_err(|_| "WorkerExportCursorUnreadable")
    };
    let start = parse(start)?;
    let end = parse(end.ok_or("WorkerExportCursorUnreadable")?)?;
    let records: Vec<Value> =
        serde_json::from_slice(copy).map_err(|_| "WorkerTransactionsUnreadable")?;
    check(&records, &start, Some(&end))
}

#[cfg(test)]
#[path = "export_cursor_tests.rs"]
mod tests;
