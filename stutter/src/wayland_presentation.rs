use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    ndjson_tail::{NdjsonTail, parse_records},
    recorder::WaylandPresentationEventRecord,
};

#[derive(Debug)]
pub struct WaylandPresentationLogReader {
    tail: NdjsonTail,
    invalid: u64,
}

impl WaylandPresentationLogReader {
    pub fn open(path: &Path) -> Result<Self> {
        Ok(Self {
            tail: NdjsonTail::from_start(path),
            invalid: 0,
        })
    }

    pub fn open_tail(path: &Path) -> Result<Self> {
        Ok(Self {
            tail: NdjsonTail::from_end(path),
            invalid: 0,
        })
    }

    pub fn read_new_events(&mut self) -> Result<Vec<WaylandPresentationEventRecord>> {
        let records = self.tail.read_records()?;
        let total = records.len();
        let events = parse_records(
            self.tail.path(),
            records,
            parse_wayland_presentation_log_line,
        );
        self.invalid += (total - events.len()) as u64;
        Ok(events)
    }

    /// Whether the log holds more than has been read.
    pub fn has_unread(&self) -> bool {
        self.tail.has_unread()
    }

    /// Records that were invalid or too long since this was last asked.
    pub fn take_lost(&mut self) -> u64 {
        std::mem::take(&mut self.invalid) + self.tail.take_oversize()
    }
}

#[derive(Debug, Deserialize)]
struct WaylandPresentationLogLine {
    #[serde(default)]
    elapsed_ms: Option<u64>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    app_id: Option<String>,
    #[serde(default)]
    surface_role: Option<String>,
    #[serde(default)]
    commit_ns: Option<u64>,
    #[serde(default)]
    presented_ns: Option<u64>,
    #[serde(default)]
    commit_to_present_ns: Option<u64>,
    #[serde(default)]
    output_name: Option<String>,
    #[serde(default)]
    refresh_ns: Option<u64>,
    #[serde(default)]
    sequence: Option<u64>,
    #[serde(default)]
    zero_copy: Option<bool>,
    #[serde(default)]
    discarded: Option<bool>,
    #[serde(default)]
    flags: Option<Vec<String>>,
    #[serde(default)]
    confidence: Option<String>,
}

fn parse_wayland_presentation_log_line(line: &str) -> Result<WaylandPresentationEventRecord> {
    let parsed: WaylandPresentationLogLine =
        serde_json::from_str(line).with_context(|| "invalid Wayland presentation NDJSON line")?;
    let commit_to_present_ns = parsed.commit_to_present_ns.or_else(|| {
        parsed
            .presented_ns
            .zip(parsed.commit_ns)
            .and_then(|(presented, commit)| presented.checked_sub(commit))
    });
    let confidence = parsed.confidence.unwrap_or_else(|| {
        if parsed.discarded.unwrap_or(false) {
            "low"
        } else if commit_to_present_ns.is_some() {
            "high"
        } else {
            "low"
        }
        .to_owned()
    });

    Ok(WaylandPresentationEventRecord {
        elapsed_ms: parsed.elapsed_ms.unwrap_or(0),
        source: parsed.source.unwrap_or_else(|| "external_log".to_owned()),
        app_id: parsed.app_id,
        surface_role: parsed.surface_role,
        commit_ns: parsed.commit_ns,
        presented_ns: parsed.presented_ns,
        commit_to_present_ns,
        output_name: parsed.output_name,
        refresh_ns: parsed.refresh_ns,
        sequence: parsed.sequence,
        zero_copy: parsed.zero_copy,
        discarded: parsed.discarded.unwrap_or(false),
        flags: parsed.flags.unwrap_or_default(),
        confidence,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn reader_parses_ndjson_and_derives_duration() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("presentation.ndjson");
        fs::write(
            &path,
            r#"{"commit_ns":1000,"presented_ns":2500,"output_name":"DP-1","zero_copy":true,"source":"gamescope"}"#,
        )
        .unwrap();
        fs::write(&path, fs::read_to_string(&path).unwrap() + "\n").unwrap();

        let mut reader = WaylandPresentationLogReader::open(&path).unwrap();
        let events = reader.read_new_events().unwrap();

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].source, "gamescope");
        assert_eq!(events[0].commit_to_present_ns, Some(1500));
        assert_eq!(events[0].zero_copy, Some(true));
    }

    #[test]
    fn reader_holds_partial_lines_until_newline() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("presentation.ndjson");
        fs::write(&path, r#"{"commit_ns":1000"#).unwrap();

        let mut reader = WaylandPresentationLogReader::open(&path).unwrap();
        assert!(reader.read_new_events().unwrap().is_empty());

        fs::write(
            &path,
            r#"{"commit_ns":1000,"presented_ns":2000}
"#,
        )
        .unwrap();
        let events = reader.read_new_events().unwrap();

        assert_eq!(events.len(), 1);
        assert_eq!(events[0].commit_to_present_ns, Some(1000));
    }
}
