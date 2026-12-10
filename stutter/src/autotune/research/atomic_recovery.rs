//! Narrow recovery for a known atomic-publication temporary.
//!
//! Callers must hold the exclusive transaction lock and prove that the name is the
//! exact next publication in that transaction. Unknown temporary files are errors.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt},
};

pub(crate) fn remove_uncommitted_temp(
    dir: &File,
    temporary: &str,
    _canonical: &str,
    owner_uid: u32,
    max_bytes: u64,
) -> anyhow::Result<bool> {
    let file = match open_temp(dir, temporary)? {
        Some(file) => file,
        None => return Ok(false),
    };
    // The canonical record wins if it already exists. Removing only a validated private
    // temporary is safe; callers still handle the canonical AlreadyExists result themselves.
    remove_open_temp(dir, temporary, file, owner_uid, max_bytes)
}

/// Recover a fixed replacement temporary while preserving the previous canonical file.
/// The caller proves exclusive ownership of the replacement transaction.
pub(crate) fn remove_uncommitted_replace_temp(
    dir: &File,
    temporary: &str,
    owner_uid: u32,
    max_bytes: u64,
) -> anyhow::Result<bool> {
    let Some(file) = open_temp(dir, temporary)? else {
        return Ok(false);
    };
    remove_open_temp(dir, temporary, file, owner_uid, max_bytes)
}

fn open_temp(dir: &File, temporary: &str) -> anyhow::Result<Option<File>> {
    match crate::syscall::openat_nofollow(dir.as_fd(), temporary) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remove_open_temp(
    dir: &File,
    temporary: &str,
    file: File,
    owner_uid: u32,
    max_bytes: u64,
) -> anyhow::Result<bool> {
    let metadata = file.metadata()?;
    anyhow::ensure!(
        metadata.is_file()
            && metadata.uid() == owner_uid
            && metadata.nlink() == 1
            && metadata.mode() & 0o077 == 0
            && metadata.len() <= max_bytes,
        "untrusted interrupted publication temporary: {temporary}"
    );
    drop(file);
    crate::syscall::remove_file_at(dir.as_fd(), temporary)?;
    dir.sync_all()?;
    Ok(true)
}
