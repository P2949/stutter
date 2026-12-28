//! Narrow recovery for a known atomic-publication temporary.
//!
//! Callers must hold the exclusive transaction lock and prove that the name is the
//! exact next publication in that transaction. Unknown temporary files are errors.

use std::{
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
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

/// A record whose temporary is all the directory holds was never published, so never acknowledged: nothing was done
/// for it, and the temporary is removed. The caller proves exclusive ownership of the directory.
pub(crate) fn remove_lone_temp(
    dir: &File,
    name: &str,
    owner_uid: u32,
    max_bytes: u64,
) -> anyhow::Result<bool> {
    let temporary = format!("{name}.tmp");
    let mut entries = std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))?;
    let lone = match entries.next() {
        Some(entry) => entry?.file_name() == temporary.as_str() && entries.next().is_none(),
        None => false,
    };
    if !lone {
        return Ok(false);
    }
    remove_uncommitted_temp(dir, &temporary, name, owner_uid, max_bytes)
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

/// The steps of one publication, so that each can be failed in a test.
pub(crate) trait PublishOps {
    fn create(&self, dir: &File, tmp: &str) -> std::io::Result<File>;
    fn write_and_sync(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()>;
    fn rename(&self, dir: &File, tmp: &str, name: &str, replace: bool) -> std::io::Result<()>;
    fn sync_dir(&self, dir: &File) -> std::io::Result<()>;
}

pub(crate) struct SystemPublishOps;

impl PublishOps for SystemPublishOps {
    fn create(&self, dir: &File, tmp: &str) -> std::io::Result<File> {
        crate::syscall::create_new_at(dir.as_fd(), tmp)
    }

    fn write_and_sync(&self, file: &mut File, bytes: &[u8]) -> std::io::Result<()> {
        file.write_all(bytes)?;
        file.sync_all()
    }

    fn rename(&self, dir: &File, tmp: &str, name: &str, replace: bool) -> std::io::Result<()> {
        if replace {
            std::fs::rename(
                format!("/proc/self/fd/{}/{tmp}", dir.as_raw_fd()),
                format!("/proc/self/fd/{}/{name}", dir.as_raw_fd()),
            )
        } else {
            crate::syscall::rename_noreplace_at(dir.as_fd(), tmp, name)
        }
    }

    fn sync_dir(&self, dir: &File) -> std::io::Result<()> {
        dir.sync_all()
    }
}
/// The one publication sequence: the whole record is written and made durable under `tmp`, then given its name, and
/// the name is made durable. A crash leaves either no record or the whole one, and at most the temporary.
pub(crate) fn publish_steps(
    dir: &File,
    tmp: &str,
    name: &str,
    bytes: &[u8],
    replace: bool,
    ops: &impl PublishOps,
) -> std::io::Result<()> {
    let mut file = ops.create(dir, tmp)?;
    ops.write_and_sync(&mut file, bytes)?;
    drop(file);
    ops.rename(dir, tmp, name, replace)?;
    ops.sync_dir(dir)
}

/// Publish a record that must not exist yet; an existing one is never overwritten.
pub(crate) fn publish_new(dir: &File, tmp: &str, name: &str, bytes: &[u8]) -> std::io::Result<()> {
    publish_steps(dir, tmp, name, bytes, false, &SystemPublishOps)
}

/// Publish a record that one contender wins: it appears whole under its name or not at all, a name already taken is
/// `AlreadyExists`, and the loser removes only the temporary it created itself. A crash leaves at most `tmp`, which
/// no reader takes for the record.
pub(crate) fn publish_exclusive(
    dir: &File,
    tmp: &str,
    name: &str,
    bytes: &[u8],
) -> std::io::Result<()> {
    let ops = SystemPublishOps;
    let mut file = ops.create(dir, tmp)?;
    let published = ops
        .write_and_sync(&mut file, bytes)
        .and_then(|()| ops.rename(dir, tmp, name, false));
    if let Err(error) = published {
        // The publication error is the one to report; a temporary that stays only refuses the next try.
        let _ = crate::syscall::remove_file_at(dir.as_fd(), tmp);
        return Err(error);
    }
    ops.sync_dir(dir)
}
