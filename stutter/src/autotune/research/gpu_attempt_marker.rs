//! Durable cross-boot uncertainty (GPU-02): a record that a GPU-exposing attempt is active, written
//! and fsynced BEFORE the external launch and sealed only after completion, health check and
//! settlement. A controller death, host lockup, boot change or crash between write and settlement
//! leaves the record behind, and an unsealed record withholds every later launch until the owner
//! reviews it (the same content-bound acknowledgement mechanism as an incident). A clean boot alone
//! never clears it; only a *proven* cancellation before dispatch (same boot, phase never advanced)
//! is released without review.

use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use serde::{Deserialize, Serialize};

pub const ACTIVE_FILE: &str = "gpu-attempt-active.json";
/// The stem an owner acknowledgement line uses for the active marker (`<stem> <hash16>`).
pub const ACK_STEM: &str = "gpu-attempt-active";
const TMP_FILE: &str = ".gpu-attempt-active.tmp";
const SEALED_PREFIX: &str = "gpu-attempt-sealed-";
const CANCELLED_PREFIX: &str = "gpu-attempt-cancelled-";
const MAX_BYTES: u64 = 8 * 1024;
const SCHEMA: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    /// Recorded, nothing external started yet.
    PreDispatch,
    /// The external launch was requested; the outcome of the work is unknown until sealed.
    Dispatched,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Marker {
    pub schema: u32,
    pub attempt_id: String,
    pub boot_id: String,
    pub started_unix: u64,
    /// The journal interval from which this attempt's health is judged.
    pub coverage_from_unix: u64,
    pub config_fingerprint: Option<String>,
    pub phase: Phase,
}

impl Marker {
    pub fn new(
        attempt_id: String,
        boot_id: String,
        started_unix: u64,
        config_fingerprint: Option<String>,
    ) -> Self {
        Self {
            schema: SCHEMA,
            attempt_id,
            boot_id,
            started_unix,
            coverage_from_unix: started_unix.saturating_sub(2),
            config_fingerprint,
            phase: Phase::PreDispatch,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Clear,
    Active {
        marker: Marker,
        hash16: String,
    },
    /// Present but unreadable, foreign, malformed or oversized: never treated as clear.
    Unreadable,
}

pub fn current_boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty() && id.len() <= 64).then(|| id.to_owned())
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

fn fsync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

fn read_marker(path: &Path) -> Option<(Marker, String)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != crate::syscall::geteuid()
        || meta.mode() & 0o022 != 0
        || meta.len() > MAX_BYTES
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    let marker: Marker = serde_json::from_slice(&bytes).ok()?;
    (marker.schema == SCHEMA && safe_id(&marker.attempt_id) && !marker.boot_id.is_empty()).then(
        || {
            (
                marker,
                stutter_core::hash::sha256_hex(&bytes)[..16].to_owned(),
            )
        },
    )
}

pub fn read_state(dir: &Path) -> State {
    let path = dir.join(ACTIVE_FILE);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => State::Clear,
        Err(_) => State::Unreadable,
        Ok(_) => read_marker(&path).map_or(State::Unreadable, |(marker, hash16)| State::Active {
            marker,
            hash16,
        }),
    }
}

fn write_tmp(dir: &Path, marker: &Marker) -> std::io::Result<std::path::PathBuf> {
    let tmp = dir.join(TMP_FILE);
    match fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    file.write_all(&serde_json::to_vec(marker).map_err(std::io::Error::other)?)?;
    file.sync_all()?;
    Ok(tmp)
}

/// Publish a new marker atomically and durably. Fails when any marker (or unreadable file) already
/// exists: one unresolved attempt blocks the next.
pub fn publish(dir: &Path, marker: &Marker) -> std::io::Result<()> {
    let tmp = write_tmp(dir, marker)?;
    let linked = fs::hard_link(&tmp, dir.join(ACTIVE_FILE));
    let _ = fs::remove_file(&tmp);
    linked?;
    fsync_dir(dir)
}

fn current(dir: &Path, attempt_id: &str) -> Option<Marker> {
    match read_state(dir) {
        State::Active { marker, .. } if marker.attempt_id == attempt_id => Some(marker),
        _ => None,
    }
}

pub fn set_phase(dir: &Path, attempt_id: &str, phase: Phase) -> std::io::Result<()> {
    let mut marker = current(dir, attempt_id)
        .ok_or_else(|| std::io::Error::other("the active attempt marker is not this attempt's"))?;
    marker.phase = phase;
    let tmp = write_tmp(dir, &marker)?;
    fs::rename(&tmp, dir.join(ACTIVE_FILE))?;
    fsync_dir(dir)
}

fn retire(dir: &Path, attempt_id: &str, prefix: &str) -> std::io::Result<()> {
    fs::rename(
        dir.join(ACTIVE_FILE),
        dir.join(format!("{prefix}{attempt_id}.json")),
    )?;
    fsync_dir(dir)
}

/// Seal after completion, health check and settlement.
pub fn seal(dir: &Path, attempt_id: &str) -> std::io::Result<()> {
    current(dir, attempt_id)
        .ok_or_else(|| std::io::Error::other("the active attempt marker is not this attempt's"))?;
    retire(dir, attempt_id, SEALED_PREFIX)
}

/// Release a marker only on positive evidence that nothing external started: it is this attempt's,
/// still `PreDispatch`, and written during the current boot. Anything else (dispatched, another
/// boot, another attempt, unreadable) stays unresolved and returns `Ok(false)`.
pub fn cancel_before_dispatch(
    dir: &Path,
    attempt_id: &str,
    boot_id: &str,
) -> std::io::Result<bool> {
    match current(dir, attempt_id) {
        Some(marker) if marker.phase == Phase::PreDispatch && marker.boot_id == boot_id => {
            retire(dir, attempt_id, CANCELLED_PREFIX)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
#[path = "gpu_attempt_marker_tests.rs"]
mod tests;
