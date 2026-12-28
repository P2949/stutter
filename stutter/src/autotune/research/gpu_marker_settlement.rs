//! Same-boot settlement of an interrupted attempt (A45-07). The controller writes this only after its independent
//! witnesses re-proved the marker's own launch: unit and invocation, process tree, worker tokens and settings. It is
//! bound to the marker's exact bytes, and retiring still needs the owner's acknowledgement of that marker.

use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

use super::{State, fsync_dir, read_state};

const PROOF_FILE: &str = "gpu-attempt-settled";

/// Records that the active marker's launch is settled, when it is one of `proven_units` in this boot. A marker that
/// names no launch, or another launch or boot, gets no proof.
pub fn record_settled(dir: &Path, proven_units: &[String], boot_id: &str) -> std::io::Result<bool> {
    let State::Active { marker, hash16 } = read_state(dir) else {
        return Ok(false);
    };
    let proven = marker.boot_id == boot_id
        && marker
            .launch_unit
            .as_ref()
            .is_some_and(|unit| proven_units.contains(unit));
    if !proven {
        return Ok(false);
    }
    let tmp = dir.join(".gpu-attempt-settled.tmp");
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
    file.write_all(hash16.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, dir.join(PROOF_FILE))?;
    fsync_dir(dir)?;
    Ok(true)
}

/// Whether the marker with `hash16` has a proof. Anything unreadable or foreign is no proof.
pub fn is_settled(dir: &Path, hash16: &str) -> bool {
    let read = || -> Option<bool> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(PROOF_FILE))
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.uid() != crate::syscall::geteuid() || meta.mode() & 0o022 != 0 {
            return None;
        }
        let mut proof = String::new();
        file.take(64).read_to_string(&mut proof).ok()?;
        Some(proof == hash16)
    };
    read().unwrap_or(false)
}
