//! Durable cross-boot uncertainty (GPU-02): a record that a GPU-exposing attempt is active, written
//! and fsynced BEFORE the external launch and sealed only after completion, health check and
//! settlement. A controller death, host lockup, boot change or crash between write and settlement
//! leaves the record behind, and an unsealed record withholds every later launch until the owner
//! reviews it (the same content-bound acknowledgement mechanism as an incident). A clean boot alone
//! never clears it; in the same boot review also needs a settlement proof (`settlement`); only a *proven* cancellation before dispatch (same boot, phase never advanced)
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
const REVIEWED_PREFIX: &str = "gpu-attempt-reviewed-";
#[path = "gpu_marker_settlement.rs"]
mod settlement;
pub use settlement::{is_settled, record_settled};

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
    /// The transient unit that was to start this attempt, so its settlement can be proven (A45-07). Absent in
    /// older markers, which are released only by a later boot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_unit: Option<String>,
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
            launch_unit: None,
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

/// Whether `id` has the shape of a kernel boot id (a lowercase hyphenated UUID), so a made-up label is not one.
pub fn is_boot_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

pub fn current_boot_id() -> Option<String> {
    let id = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let id = id.trim();
    (!id.is_empty() && id.len() <= 64).then(|| id.to_owned())
}

/// An attempt identity that cannot collide with another attempt, a process that reuses this pid, or an
/// earlier boot: the time, the pid and 128 bits from the kernel's random source.
pub fn new_attempt_id(now_unix: u64) -> Option<String> {
    let mut bytes = [0_u8; 16];
    File::open("/dev/urandom")
        .ok()?
        .read_exact(&mut bytes)
        .ok()?;
    let random: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let id = format!("{now_unix}-{}-{random}", std::process::id());
    safe_id(&id).then_some(id)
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

/// The only legal transition is `PreDispatch` -> `Dispatched`, in the boot that wrote the marker. A marker
/// never moves back, never repeats a phase and is never advanced by another boot.
pub fn set_phase(dir: &Path, attempt_id: &str, phase: Phase) -> std::io::Result<()> {
    let mut marker = current(dir, attempt_id)
        .ok_or_else(|| std::io::Error::other("the active attempt marker is not this attempt's"))?;
    if marker.phase != Phase::PreDispatch || phase != Phase::Dispatched {
        return Err(std::io::Error::other("illegal attempt phase transition"));
    }
    if current_boot_id().as_deref() != Some(marker.boot_id.as_str()) {
        return Err(std::io::Error::other(
            "the attempt marker belongs to another boot",
        ));
    }
    marker.phase = phase;
    let tmp = write_tmp(dir, &marker)?;
    fs::rename(&tmp, dir.join(ACTIVE_FILE))?;
    fsync_dir(dir)
}

/// Move the active marker to a history name without ever replacing an existing file (a rename would): the
/// name is created with a hard link, which fails when it exists, and only then is the active name removed.
fn retire_as(dir: &Path, name: &str) -> std::io::Result<()> {
    let (active, history) = (dir.join(ACTIVE_FILE), dir.join(name));
    match fs::hard_link(&active, &history) {
        Ok(()) => {}
        // A crash after the history link but before the unlink left both names. That is finished work, not a
        // conflict, but only when the history name is this very marker (same file or identical bytes); anything
        // else already at that name is never adopted and never replaced.
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            use std::os::unix::fs::MetadataExt;
            let (a, h) = (
                fs::symlink_metadata(&active)?,
                fs::symlink_metadata(&history)?,
            );
            let same_file = a.dev() == h.dev() && a.ino() == h.ino();
            if !same_file
                && (!h.is_file()
                    || h.len() > MAX_BYTES
                    || a.len() > MAX_BYTES
                    || fs::read(&active)? != fs::read(&history)?)
            {
                return Err(error);
            }
        }
        Err(error) => return Err(error),
    }
    fsync_dir(dir)?;
    fs::remove_file(&active)?;
    fsync_dir(dir)
}

fn retire(dir: &Path, attempt_id: &str, prefix: &str) -> std::io::Result<()> {
    retire_as(dir, &format!("{prefix}{attempt_id}.json"))
}

/// Seal after completion, health check and settlement: only a dispatched attempt, in the boot that wrote it.
pub fn seal(dir: &Path, attempt_id: &str) -> std::io::Result<()> {
    let marker = current(dir, attempt_id)
        .ok_or_else(|| std::io::Error::other("the active attempt marker is not this attempt's"))?;
    if marker.phase != Phase::Dispatched {
        return Err(std::io::Error::other("only a dispatched attempt is sealed"));
    }
    if current_boot_id().as_deref() != Some(marker.boot_id.as_str()) {
        return Err(std::io::Error::other(
            "the attempt marker belongs to another boot",
        ));
    }
    retire(dir, attempt_id, SEALED_PREFIX)
}

/// What retiring an owner-reviewed interrupted attempt did.
#[derive(Debug, PartialEq, Eq)]
pub enum Retirement {
    /// Preserved byte for byte as a reviewed record; the active name is free.
    Retired,
    /// Nothing to retire.
    NoMarker,
    /// Reviewed, but not proven settled: it stays and keeps blocking.
    NotSettled,
    /// The marker on disk is not the one that was reviewed.
    NotTheReviewedMarker,
}

/// Retire the active marker after the owner reviewed exactly it (`reviewed_hash16`). The marker is
/// preserved unchanged under a name carrying its attempt id and hash, never replacing anything. It is
/// retired only when settlement is verified: its boot is not the running boot (every process of an earlier
/// boot is gone), or the caller proved the same-boot attempt settled. Review alone never settles a
/// possibly running workload.
pub fn retire_reviewed(
    dir: &Path,
    reviewed_hash16: &str,
    running_boot: &str,
    same_boot_settled: bool,
) -> std::io::Result<Retirement> {
    let (marker, hash16) = match read_state(dir) {
        State::Clear => return Ok(Retirement::NoMarker),
        State::Unreadable => return Ok(Retirement::NotTheReviewedMarker),
        State::Active { marker, hash16 } => (marker, hash16),
    };
    if hash16 != reviewed_hash16 {
        return Ok(Retirement::NotTheReviewedMarker);
    }
    if marker.boot_id == running_boot && !same_boot_settled {
        return Ok(Retirement::NotSettled);
    }
    retire_as(
        dir,
        &format!("{REVIEWED_PREFIX}{}-{hash16}.json", marker.attempt_id),
    )?;
    Ok(Retirement::Retired)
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

/// Retire a marker whose launch was proven never to have been requested, even though it had been marked dispatched
/// (the manager refused before accepting anything). Same boot and the exact attempt only; no other phase or boot is
/// released, and an ambiguous transmission never reaches this.
pub fn cancel_proven_undispatched(
    dir: &Path,
    attempt_id: &str,
    boot_id: &str,
) -> std::io::Result<bool> {
    match current(dir, attempt_id) {
        Some(marker) if marker.boot_id == boot_id => {
            retire(dir, attempt_id, CANCELLED_PREFIX)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
#[path = "gpu_attempt_marker_tests.rs"]
mod tests;
