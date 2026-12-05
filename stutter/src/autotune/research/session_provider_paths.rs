//! File identities used by session recovery. Keep pathname, object and helper-content checks together.

use std::{
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use super::OwnedProcess;
use crate::autotune::research::scripted_input::seat_socket_sink::trusted_helper;

/// The device and inode of what is at `path`, without following a link.
pub(super) fn identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|meta| (meta.dev(), meta.ino()))
}

/// Whether anything at `path` remains; an unreadable path counts as remaining.
pub(super) fn remains(path: &std::path::Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

/// Retire only a ready path whose recorded object remains and whose exact cgroup generation settled.
pub(super) fn recover_ready_paths(
    ready: Vec<(PathBuf, u64, u64)>,
    cgroup_settled: bool,
) -> Vec<PathBuf> {
    ready
        .into_iter()
        .filter_map(|(path, device, inode)| match identity(&path) {
            // `identity` is optional, so distinguish proven absence from unreadable state.
            None if remains(&path) => Some(path),
            None => None,
            Some((found_device, found_inode))
                if cgroup_settled && (found_device, found_inode) == (device, inode) =>
            {
                std::fs::remove_file(&path).err().map(|_| path)
            }
            Some(_) => Some(path),
        })
        .collect()
}

/// Bind recovery to launch configuration and helper bytes without retaining their private content.
pub(super) fn process_definition_sha256(processes: &[OwnedProcess], uid: u32) -> Option<String> {
    let executables = processes
        .iter()
        .map(|process| {
            let path = process.argv.first()?;
            let named = trusted_helper(Path::new(path), uid).ok()?;
            let program = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(path)
                .ok()?;
            let opened = program.metadata().ok()?;
            if (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
                return None;
            }
            Some((
                opened.dev(),
                opened.ino(),
                stutter_core::hash::sha256_reader_hex(program).ok()?,
            ))
        })
        .collect::<Option<Vec<_>>>()?;
    let bytes = serde_json::to_vec(&(processes, executables)).ok()?;
    Some(stutter_core::hash::sha256_hex(&bytes))
}
