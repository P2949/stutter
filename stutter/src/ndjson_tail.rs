//! A bounded tail of an external NDJSON log that another program appends to (PLAN T-08). Each poll reads a bounded
//! amount of a regular file, an over-long record is discarded to its newline and counted, and a replaced or truncated
//! log restarts from its beginning without mixing the two. What a replaced log still held is read first; what could
//! not be read is counted.

use std::{
    io::{Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};

/// Most bytes one poll reads; the rest stays in the file for the next.
const MAX_POLL_BYTES: u64 = 1024 * 1024;
/// Longest record kept.
const MAX_RECORD_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) struct NdjsonTail {
    path: PathBuf,
    offset: u64,
    identity: Option<(u64, u64)>,
    /// The log last read, held so that its end can still be read once another takes its name.
    held: Option<std::fs::File>,
    pending: Vec<u8>,
    discarding: bool,
    /// Records dropped for being over the limit, or left unread in a replaced log.
    oversize: u64,
    taken: u64,
}

impl NdjsonTail {
    pub(crate) fn from_start(path: &Path) -> Self {
        Self {
            path: path.to_path_buf(),
            offset: 0,
            identity: None,
            held: None,
            pending: Vec::new(),
            discarding: false,
            oversize: 0,
            taken: 0,
        }
    }

    /// Starts after whatever the log already holds.
    pub(crate) fn from_end(path: &Path) -> Self {
        let mut tail = Self::from_start(path);
        if let Ok(mut file) = crate::mangohud::open_regular(path)
            && let Ok(meta) = file.metadata()
        {
            tail.offset = meta.len();
            tail.identity = Some((meta.dev(), meta.ino()));
            // A line half written when the tail starts is not a record; its rest is skipped, not counted invalid.
            let mut last = *b"\n";
            if meta.len() > 0
                && file.seek(SeekFrom::Start(meta.len() - 1)).is_ok()
                && file.read_exact(&mut last).is_ok()
            {
                tail.discarding = last[0] != b'\n';
            }
            tail.held = Some(file);
        }
        tail
    }

    /// Whether something written has not been given as a record: more in the log, in a log since removed or renamed,
    /// or a last line never finished.
    pub(crate) fn has_unread(&self) -> bool {
        let more = |meta: std::fs::Metadata| meta.is_file() && meta.len() > self.offset;
        (!self.pending.is_empty() && !self.discarding)
            || std::fs::symlink_metadata(&self.path).is_ok_and(more)
            || self
                .held
                .as_ref()
                .is_some_and(|held| held.metadata().is_ok_and(more))
    }

    /// Records dropped for being over the limit since this was last asked.
    pub(crate) fn take_oversize(&mut self) -> u64 {
        let new = self.oversize - self.taken;
        self.taken = self.oversize;
        new
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The complete, non-blank records that arrived, within this poll's bound.
    pub(crate) fn read_records(&mut self) -> Result<Vec<String>> {
        let mut file = match crate::mangohud::open_regular(&self.path) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(err).with_context(|| format!("failed to open {}", self.path.display()));
            }
        };
        let meta = file.metadata()?;
        let identity = (meta.dev(), meta.ino());
        let replaced = self.identity.is_some_and(|seen| seen != identity);
        let mut records = Vec::new();
        if replaced || meta.len() < self.offset {
            // A truncated log's end is gone; a replaced one's is still in the handle held.
            if replaced && let Some(mut old) = self.held.take() {
                old.seek(SeekFrom::Start(self.offset))?;
                (&mut old)
                    .take(MAX_POLL_BYTES)
                    .read_to_end(&mut self.pending)?;
                self.take_lines(&mut records);
                if old.stream_position()? < old.metadata()?.len() {
                    self.oversize += 1;
                }
            }
            if !self.pending.is_empty() {
                self.oversize += 1;
            }
            self.offset = 0;
            self.pending.clear();
            self.discarding = false;
        }
        self.identity = Some(identity);

        file.seek(SeekFrom::Start(self.offset))?;
        let read = (&mut file)
            .take(MAX_POLL_BYTES)
            .read_to_end(&mut self.pending)?;
        self.offset += read as u64;
        self.held = Some(file);

        self.take_lines(&mut records);
        if self.pending.len() > MAX_RECORD_BYTES {
            if !self.discarding {
                self.oversize += 1;
                self.warn_oversize();
            }
            self.discarding = true;
            self.pending.clear();
        }
        Ok(records)
    }

    /// Moves the complete lines of what is pending into `records`.
    fn take_lines(&mut self, records: &mut Vec<String>) {
        let mut start = 0;
        while let Some(length) = self.pending[start..].iter().position(|byte| *byte == b'\n') {
            let line = &self.pending[start..start + length];
            start += length + 1;
            if std::mem::take(&mut self.discarding) {
                continue;
            }
            if line.len() > MAX_RECORD_BYTES {
                self.oversize += 1;
                self.warn_oversize();
                continue;
            }
            let record = String::from_utf8_lossy(line);
            if !record.trim().is_empty() {
                records.push(record.into_owned());
            }
        }
        self.pending.drain(..start);
    }

    fn warn_oversize(&self) {
        log::warn!(
            "log_record_discarded path={} oversize_total={}",
            self.path.display(),
            self.oversize
        );
    }
}

/// Parses each record on its own: a malformed one is reported and counted, and the valid ones around it are kept.
pub(crate) fn parse_records<T>(
    path: &Path,
    records: Vec<String>,
    parse: impl Fn(&str) -> Result<T>,
) -> Vec<T> {
    let total = records.len();
    let parsed: Vec<T> = records
        .iter()
        .filter_map(|record| parse(record).ok())
        .collect();
    if parsed.len() < total {
        log::warn!(
            "log_records_invalid path={} invalid={} batch={total}",
            path.display(),
            total - parsed.len()
        );
    }
    parsed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poll_is_bounded_and_oversize_and_replaced_logs_are_handled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.ndjson");
        let big = "x".repeat(MAX_RECORD_BYTES * 3);
        let filler = "{}\n".repeat(MAX_POLL_BYTES as usize / 3);
        std::fs::write(&path, format!("a\n{big}\nb\n{filler}last\n")).unwrap();
        let mut tail = NdjsonTail::from_start(&path);
        let first = tail.read_records().unwrap();
        assert_eq!(&first[..2], ["a", "b"]);
        assert!(tail.offset <= MAX_POLL_BYTES);
        assert_eq!(tail.oversize, 1);
        let rest = tail.read_records().unwrap();
        assert_eq!(rest.last().map(String::as_str), Some("last"));

        // Another file under the same name is read from its start, even when it is longer.
        let next = dir.path().join("next");
        std::fs::write(&next, format!("new\n{filler}{filler}")).unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(tail.read_records().unwrap()[0], "new");

        std::fs::remove_file(&path).unwrap();
        assert!(tail.read_records().unwrap().is_empty());
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), &path).unwrap();
        assert!(tail.read_records().is_err());
    }

    #[test]
    fn an_in_place_truncation_restarts_from_the_top_and_a_fifo_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.ndjson");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();
        let mut tail = NdjsonTail::from_start(&path);
        assert_eq!(tail.read_records().unwrap().len(), 3);
        std::fs::write(&path, "four\n").unwrap();
        assert_eq!(tail.read_records().unwrap(), ["four"]);

        let fifo = dir.path().join("fifo.ndjson");
        // mkfifo through the tool keeps unsafe out of this module.
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let mut tail = NdjsonTail::from_start(&fifo);
        let started = std::time::Instant::now();
        assert!(tail.read_records().is_err(), "a FIFO is not a log");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "no blocking open"
        );
    }

    #[test]
    fn a_replaced_log_is_read_out_and_a_tail_starting_mid_line_skips_its_rest() {
        use std::io::Write;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log.ndjson");
        std::fs::write(&path, "old\nhalf").unwrap();
        let mut tail = NdjsonTail::from_end(&path);
        let mut log = std::fs::File::options().append(true).open(&path).unwrap();
        log.write_all(b"-written\none\n").unwrap();
        assert_eq!(tail.read_records().unwrap(), ["one"]);

        // Written after the last poll and before the replacement, with a last line never finished.
        log.write_all(b"two\nunfinished").unwrap();
        assert!(tail.has_unread());
        let next = dir.path().join("next");
        std::fs::write(&next, "three\n").unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(tail.read_records().unwrap(), ["two", "three"]);
        assert_eq!(tail.take_oversize(), 1);
        assert!(!tail.has_unread());

        // An unfinished last line, and records left in a log that was removed, are both unread.
        std::fs::write(&next, "four\nfive").unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(tail.read_records().unwrap(), ["four"]);
        assert!(tail.has_unread(), "a line never finished");
        let mut log = std::fs::File::options().append(true).open(&path).unwrap();
        log.write_all(b"\n").unwrap();
        assert_eq!(tail.read_records().unwrap(), ["five"]);
        log.write_all(b"six\n").unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(tail.has_unread(), "written to a log since removed");
    }

    #[test]
    fn a_malformed_record_does_not_take_the_valid_ones_with_it() {
        let parsed = parse_records(
            Path::new("log"),
            vec!["1".into(), "nope".into(), "3".into()],
            |record| Ok(record.parse::<u32>()?),
        );
        assert_eq!(parsed, [1, 3]);
    }
}
