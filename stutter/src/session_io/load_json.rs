use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;

/// The largest single JSON document a report reads whole.
pub(super) const MAX_JSON_BYTES: u64 = 256 * 1024 * 1024;
/// The largest NDJSON artifact a report streams; a valid long recording is far below it.
pub(super) const MAX_NDJSON_BYTES: u64 = 16 * 1024 * 1024 * 1024;

/// Open `path` for reading without ever blocking on it: only a regular file within `max_bytes` is accepted (a FIFO,
/// device or directory is refused, never waited on), and the returned reader can read no more than the bound even if the
/// file grows meanwhile.
fn open_bounded(path: &Path, max_bytes: u64) -> Result<std::io::Take<fs::File>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("failed to stat {}", path.display()))?;
    ensure!(
        metadata.file_type().is_file(),
        "{} is not a regular file",
        path.display()
    );
    ensure!(
        metadata.size() <= max_bytes,
        "{} is larger than the {max_bytes}-byte report bound",
        path.display()
    );
    Ok(file.take(max_bytes))
}

pub(super) fn load_json_file<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let file = open_bounded(path, MAX_JSON_BYTES)?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("failed to parse {}", path.display()))
}

pub(super) fn load_ndjson_file_filtered<T: DeserializeOwned, F: Fn(&T) -> bool>(
    path: &Path,
    filter: F,
) -> Result<Vec<T>> {
    let reader = std::io::BufReader::new(open_bounded(path, MAX_NDJSON_BYTES)?);
    let mut results = Vec::new();
    let deserializer = serde_json::Deserializer::from_reader(reader);
    let iter = deserializer.into_iter::<T>();
    for item in iter {
        let val = item.with_context(|| format!("failed to parse {}", path.display()))?;
        if filter(&val) {
            results.push(val);
        }
    }
    Ok(results)
}

pub(super) fn count_ndjson_file<T: DeserializeOwned>(path: &Path) -> Result<usize> {
    let reader = std::io::BufReader::new(open_bounded(path, MAX_NDJSON_BYTES)?);
    let deserializer = serde_json::Deserializer::from_reader(reader);
    let iter = deserializer.into_iter::<T>();
    let mut count = 0usize;
    for item in iter {
        item.with_context(|| format!("failed to parse {}", path.display()))?;
        count = count
            .checked_add(1)
            .context("too many records in the artifact")?;
    }
    Ok(count)
}

#[cfg(test)]
#[path = "load_json_tests.rs"]
mod tests;
