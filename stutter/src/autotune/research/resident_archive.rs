//! Bounded storage of per-attempt resident evidence. One long attempt alone holds thousands of epochs and far more raw
//! frame events than a single small record can carry, so every attempt is written to its own chunk file and a small
//! manifest, published last, names each chunk with its size and digest. A reader accepts nothing but exactly what the
//! manifest names: a missing, truncated, altered or extra-named chunk refuses the whole archive. Writing is idempotent,
//! so a persistence interrupted between chunks is completed by the retry, and a conflicting file is never replaced.

use std::{collections::BTreeMap, fs::File};

use anyhow::Context;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::autotune::research::report_store::{
    read_private, read_private_bounded, write_new_bounded,
};

/// The largest chunk: one attempt's rows. Above the observer's own per-attempt event bounds.
pub const MAX_CHUNK_BYTES: u64 = 32 * 1024 * 1024;
/// The most attempts one study archive may name; the manifest stays within the small record bound.
pub const MAX_CHUNKS: usize = 256;
const MANIFEST_MAX: u64 = 64 * 1024;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chunk {
    file: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    chunks: Vec<Chunk>,
}

pub fn chunk_name(manifest: &str, index: usize) -> String {
    let stem = manifest.strip_suffix(".json").unwrap_or(manifest);
    format!("{stem}.{index:03}.json")
}

/// Publish `bytes` under `name`, or confirm that exactly these bytes are already there.
fn publish(dir: &File, name: &str, uid: u32, bytes: &[u8], max: u64) -> anyhow::Result<()> {
    match write_new_bounded(dir, name, bytes, max) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            anyhow::ensure!(
                read_private_bounded(dir, name, uid, max)? == bytes,
                "{name} already exists with different content"
            );
            Ok(())
        }
        Err(error) => Err(error),
    }
}

/// The files `rows` would be stored as: each chunk, then the manifest. Nothing is written.
/// Which chunk holds each attempt process's row, from one walk of the archive (A48-07). A replay that asks for every
/// attempt's row then decodes each chunk once to index it and once to read it, not the whole archive every time.
pub struct AttemptIndex {
    chunks: Vec<Chunk>,
    /// By attempt, pid and start time; `None` where more than one row claims them, so a duplicate cannot hide another.
    positions: BTreeMap<(u64, u64, u64), Option<usize>>,
}

impl AttemptIndex {
    pub fn of(dir: &File, manifest: &str, uid: u32) -> anyhow::Result<Self> {
        let mut positions = BTreeMap::new();
        let (index, _, _) = load_manifest(dir, manifest, uid)?;
        for (position, chunk) in index.chunks.iter().enumerate() {
            let row = read_chunk(dir, chunk, uid)?;
            let key = (
                row["attempt"].as_u64(),
                row["pid"].as_u64(),
                row["start_ticks"].as_u64(),
            );
            if let (Some(attempt), Some(pid), Some(start)) = key {
                positions
                    .entry((attempt, pid, start))
                    .and_modify(|held| *held = None)
                    .or_insert(Some(position));
            }
        }
        Ok(Self {
            chunks: index.chunks,
            positions,
        })
    }

    /// The one row of this attempt process, read and verified again. `None` when there is none or more than one.
    pub fn row(&self, dir: &File, uid: u32, attempt: u64, pid: u64, start: u64) -> Option<Value> {
        let position = (*self.positions.get(&(attempt, pid, start))?)?;
        read_chunk(dir, self.chunks.get(position)?, uid).ok()
    }
}

#[cfg(test)]
pub fn encode(manifest: &str, rows: &[Value]) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    let rows = rows
        .iter()
        .map(serde_json::to_vec)
        .collect::<Result<Vec<_>, _>>()?;
    encode_chunks(manifest, rows)
}

/// One chunk of an archive being assembled: its bytes, or what an already written chunk is (its size and digest, read
/// from disk and let go), so a long study's chunks are not all held while the manifest is made.
pub enum Row {
    Held(Vec<u8>),
    Written { bytes: u64, sha256: String },
}

/// As `encode`, for rows already serialized: a chunk written earlier keeps its very bytes.
#[cfg(test)]
pub fn encode_chunks(manifest: &str, rows: Vec<Vec<u8>>) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    encode_rows(manifest, rows.into_iter().map(Row::Held).collect())
}

/// The files still to write for `rows` (the held chunks, then the manifest, which names every chunk).
pub fn encode_rows(manifest: &str, rows: Vec<Row>) -> anyhow::Result<Vec<(String, Vec<u8>)>> {
    anyhow::ensure!(
        rows.len() <= MAX_CHUNKS,
        "too many attempts for one archive"
    );
    let mut files = Vec::with_capacity(rows.len() + 1);
    let mut chunks = Vec::with_capacity(rows.len());
    for (index, row) in rows.into_iter().enumerate() {
        let file = chunk_name(manifest, index);
        let (size, sha256, held) = match row {
            Row::Held(bytes) => (
                bytes.len() as u64,
                stutter_core::hash::sha256_hex(&bytes),
                Some(bytes),
            ),
            Row::Written { bytes, sha256 } => (bytes, sha256, None),
        };
        anyhow::ensure!(
            size <= MAX_CHUNK_BYTES,
            "one attempt's evidence exceeds the chunk bound"
        );
        chunks.push(Chunk {
            file: file.clone(),
            bytes: size,
            sha256,
        });
        if let Some(bytes) = held {
            files.push((file, bytes));
        }
    }
    // What is written must be readable: the total a reader will accept is the bound on what is written (A48-07).
    anyhow::ensure!(
        chunks.iter().map(|chunk| chunk.bytes).sum::<u64>() <= MAX_ARCHIVE_BYTES,
        "the archive would exceed the total bound a reader accepts"
    );
    let index = serde_json::to_vec(&Manifest { schema: 2, chunks })?;
    anyhow::ensure!(index.len() as u64 <= MANIFEST_MAX, "manifest too large");
    files.push((manifest.to_owned(), index));
    Ok(files)
}

/// Write the encoded files, the manifest (last) making the archive visible.
pub fn write(dir: &File, uid: u32, files: &[(String, Vec<u8>)]) -> anyhow::Result<()> {
    for (name, bytes) in files {
        publish(dir, name, uid, bytes, MAX_CHUNK_BYTES)
            .with_context(|| format!("archiving {name}"))?;
    }
    Ok(())
}

/// The most raw bytes one archive may declare in total, whatever way it is read: the manifest's own sizes are summed
/// with checked arithmetic before any chunk is opened.
pub const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
#[cfg(test)]
/// The most raw bytes `read` will materialize as one decoded value. A decoded JSON value is many times its text, so a
/// larger archive is walked one chunk at a time with `for_each_chunk` instead of being held whole.
pub const MAX_MATERIALIZED_BYTES: u64 = 128 * 1024 * 1024;
/// The most raw bytes `read_where` retains. Measured (A45-12): a decoded JSON value of dense small objects costs about 25
/// times its text in resident memory, so 128 MiB retained peaked at 3.2 GiB; 32 MiB keeps the worst case near 1.6 GiB
/// including the chunk being decoded. A real row is far smaller than the worst case.
pub const MAX_RETAINED_BYTES: u64 = 32 * 1024 * 1024;

/// The manifest named `manifest`, validated: its schema, its chunk count and names, each declared size, and the
/// declared total, before any chunk is read or allocated.
fn load_manifest(dir: &File, manifest: &str, uid: u32) -> anyhow::Result<(Manifest, Vec<u8>, u64)> {
    let bytes = read_private(dir, manifest, uid)?;
    let index: Manifest = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(
        index.schema == 2 && index.chunks.len() <= MAX_CHUNKS,
        "unsupported archive manifest"
    );
    let mut declared: u64 = 0;
    for (position, chunk) in index.chunks.iter().enumerate() {
        anyhow::ensure!(
            chunk.file == chunk_name(manifest, position),
            "archive manifest names an unexpected file"
        );
        anyhow::ensure!(
            chunk.bytes <= MAX_CHUNK_BYTES,
            "archive chunk {} declares more than the chunk bound",
            chunk.file
        );
        declared = declared
            .checked_add(chunk.bytes)
            .filter(|total| *total <= MAX_ARCHIVE_BYTES)
            .ok_or_else(|| anyhow::anyhow!("archive declares more than the archive bound"))?;
    }
    Ok((index, bytes, declared))
}

/// One chunk, read and verified against the manifest, then decoded.
fn read_chunk(dir: &File, chunk: &Chunk, uid: u32) -> anyhow::Result<Value> {
    // A chunk the manifest names but cannot be read is damage, never mistaken for an absent archive.
    let data = read_private_bounded(dir, &chunk.file, uid, MAX_CHUNK_BYTES)
        .map_err(|error| anyhow::anyhow!("archive chunk {}: {error:#}", chunk.file))?;
    anyhow::ensure!(
        data.len() as u64 == chunk.bytes && stutter_core::hash::sha256_hex(&data) == chunk.sha256,
        "archive chunk {} is not what the manifest records",
        chunk.file
    );
    Ok(serde_json::from_slice(&data)?)
}

/// Visit each verified chunk in order, holding only one decoded chunk at a time; returns the manifest's own bytes. The
/// replay readers that can fold a chunk and let it go use this instead of `read`.
pub fn for_each_chunk(
    dir: &File,
    manifest: &str,
    uid: u32,
    max_declared: u64,
    mut visit: impl FnMut(usize, Value) -> anyhow::Result<()>,
) -> anyhow::Result<Vec<u8>> {
    let (index, bytes, declared) = load_manifest(dir, manifest, uid)?;
    anyhow::ensure!(
        declared <= max_declared,
        "archive is too large to hold whole; walk it with for_each_chunk"
    );
    for (position, chunk) in index.chunks.iter().enumerate() {
        visit(position, read_chunk(dir, chunk, uid)?)?;
    }
    Ok(bytes)
}

#[cfg(test)]
/// The rows of the archive named `manifest`, and the manifest's own bytes (its digest covers every chunk's digest). An
/// absent manifest is the usual not-found error. The whole archive is held, so its declared size is bounded first.
pub fn read(dir: &File, manifest: &str, uid: u32) -> anyhow::Result<(Vec<Value>, Vec<u8>)> {
    let mut rows = Vec::new();
    let bytes = for_each_chunk(dir, manifest, uid, MAX_MATERIALIZED_BYTES, |_, row| {
        rows.push(row);
        Ok(())
    })?;
    Ok((rows, bytes))
}

#[cfg(test)]
/// The rows of the archive that `keep` accepts, as one JSON array, decoding one row at a time so rows nobody asked
/// about are never held. For the replay readers that only ever look at a few attempts' rows.
pub fn read_where(
    dir: &File,
    manifest: &str,
    uid: u32,
    keep: impl Fn(&Value) -> bool,
) -> anyhow::Result<Value> {
    read_where_within(dir, manifest, uid, MAX_RETAINED_BYTES, keep, |row| row)
}

/// `read_where` for a reader that needs only part of each selected row: `project` cuts every kept row down before it is
/// counted or retained, so a field the reader never looks at (a window's per-interval epochs) neither spends the retention
/// bound nor makes a legal archive unreadable. The bound is still enforced on what is actually retained.
pub fn read_where_projected(
    dir: &File,
    manifest: &str,
    uid: u32,
    keep: impl Fn(&Value) -> bool,
    project: impl Fn(Value) -> Value,
) -> anyhow::Result<Value> {
    read_where_within(dir, manifest, uid, MAX_RETAINED_BYTES, keep, project)
}

/// `read_where` with an explicit bound on what is retained: the archive may be walked up to its full declared size, but
/// the rows kept are never more than `retained_max` bytes, so a predicate that selects nearly everything cannot
/// materialize the whole archive.
fn read_where_within(
    dir: &File,
    manifest: &str,
    uid: u32,
    retained_max: u64,
    keep: impl Fn(&Value) -> bool,
    project: impl Fn(Value) -> Value,
) -> anyhow::Result<Value> {
    let (mut rows, mut retained) = (Vec::new(), 0_u64);
    for_each_chunk(dir, manifest, uid, MAX_ARCHIVE_BYTES, |_, row| {
        if keep(&row) {
            let row = project(row);
            retained = retained.saturating_add(row.to_string().len() as u64);
            anyhow::ensure!(
                retained <= retained_max,
                "the rows selected from the archive exceed the {retained_max} byte retention bound"
            );
            rows.push(row);
        }
        Ok(())
    })?;
    Ok(Value::Array(rows))
}

#[cfg(test)]
#[path = "resident_archive_tests.rs"]
mod tests;

/// Test fixtures: replace the archive named `manifest` in `dir` with `rows`, consistently (as someone with write access
/// to the study could), so a test can show what the readers still refuse.
#[cfg(test)]
pub fn rewrite_for_test(dir: &std::path::Path, manifest: &str, rows: &[Value]) {
    use std::os::unix::fs::PermissionsExt;
    for (name, bytes) in encode(manifest, rows).unwrap() {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[cfg(test)]
pub fn rows_for_test(dir: &std::path::Path, manifest: &str) -> Vec<Value> {
    let file = File::from(crate::syscall::open_dir_no_symlinks(dir).unwrap());
    read(&file, manifest, crate::syscall::geteuid()).unwrap().0
}

/// A window row without its per-interval `epochs`: what the readers that count a window's totals need. Only the action
/// replay reads the epochs themselves.
pub fn without_epochs(mut row: Value) -> Value {
    if let Some(fields) = row.as_object_mut() {
        fields.remove("epochs");
    }
    row
}
