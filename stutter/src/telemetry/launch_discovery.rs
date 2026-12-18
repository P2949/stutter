//! Finds the launches that `stutter game-run` recorded, and verifies each against live state.
//!
//! A record is correlation data: it is trusted only after the capture directory passes the
//! confinement checks, the record names this boot and this user, and the recorded process is still
//! the same live process (same start ticks). Anything else is a typed rejection.
use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{
    frame_source::LiveProcess,
    proc_view::live_process,
    session::{ConfinedDir, ConfinementError},
};
use crate::game_run::{LaunchRecord, read_launch_record};

/// Verified launches one discovery pass returns.
const MAX_LAUNCHES: usize = 64;
/// Capture directories one pass will order; a root holding more is refused rather than partly read.
const MAX_SCANNED: usize = 4096;

/// Why a whole capture root could not be searched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscoveryError {
    /// The root exists but is not a private directory of this user's.
    UnsafeRoot,
    TooManyCaptures,
    /// A directory entry could not be listed or inspected (other than one that vanished): a launch may be hidden behind it.
    UnreadableEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchRejection {
    UnsafeDirectory,
    BadRecord,
    OtherBoot,
    OtherUser,
    ProcessGone,
    ProcessReplaced,
}

#[derive(Clone, Debug)]
pub struct DiscoveredLaunch {
    pub dir: PathBuf,
    pub record: LaunchRecord,
    pub live: LiveProcess,
}

/// Verifies one capture directory.
pub fn verify_launch(
    dir: &Path,
    uid: u32,
    boot_id: &str,
    proc_root: &Path,
) -> Result<DiscoveredLaunch, LaunchRejection> {
    let record = read_launch_record(dir, uid).map_err(|error| {
        if error
            .downcast_ref::<crate::game_run::UnsafeCapture>()
            .is_some()
        {
            LaunchRejection::UnsafeDirectory
        } else {
            LaunchRejection::BadRecord
        }
    })?;
    if record.boot_id != boot_id {
        return Err(LaunchRejection::OtherBoot);
    }
    if record.uid != uid {
        return Err(LaunchRejection::OtherUser);
    }
    let live = live_process(proc_root, record.pid).ok_or(LaunchRejection::ProcessGone)?;
    if live.start_ticks != record.start_ticks || live.uid != uid {
        return Err(LaunchRejection::ProcessReplaced);
    }
    Ok(DiscoveredLaunch {
        dir: dir.to_owned(),
        record,
        live,
    })
}

/// The newest verified launches under `root`, newest first. A rejected directory is skipped, never guessed at; every
/// directory is ordered before any is dropped, so an old one can never hide a newer launch. A missing root is empty.
pub fn discover(
    root: &Path,
    uid: u32,
    boot_id: &str,
    proc_root: &Path,
) -> Result<Vec<DiscoveredLaunch>, DiscoveryError> {
    match ConfinedDir::open(root, uid) {
        Ok(_) => {}
        Err(ConfinementError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Vec::new());
        }
        Err(_) => return Err(DiscoveryError::UnsafeRoot),
    }
    let entries = fs::read_dir(root).map_err(|_| DiscoveryError::UnsafeRoot)?;
    let mut dirs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| DiscoveryError::UnreadableEntry)?;
        let meta = match fs::symlink_metadata(entry.path()) {
            Ok(meta) => meta,
            // An entry that vanished since it was listed holds no launch.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(DiscoveryError::UnreadableEntry),
        };
        let (true, Ok(modified)) = (meta.file_type().is_dir(), meta.modified()) else {
            continue;
        };
        if dirs.len() == MAX_SCANNED {
            return Err(DiscoveryError::TooManyCaptures);
        }
        dirs.push((modified, entry.path()));
    }
    dirs.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    Ok(dirs
        .into_iter()
        .filter_map(|(_, dir)| verify_launch(&dir, uid, boot_id, proc_root).ok())
        .take(MAX_LAUNCHES)
        .collect())
}
