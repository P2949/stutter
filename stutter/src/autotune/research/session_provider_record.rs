//! The session's durable record file and the boot identity it is bound to.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt},
};

pub(super) fn boot_id() -> Option<String> {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

/// The record directory is pinned before any access to its entries.
pub(super) struct RecoveryRecord {
    pub(super) dir: File,
    pub(super) name: String,
}

impl RecoveryRecord {
    pub(super) fn open(path: &std::path::Path, uid: u32) -> anyhow::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("missing record directory"))?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow::anyhow!("invalid record name"))?;
        let dir = File::from(crate::syscall::open_dir_no_symlinks(parent)?);
        let meta = dir.metadata()?;
        anyhow::ensure!(
            meta.uid() == uid && meta.mode() & 0o022 == 0,
            "untrusted record directory"
        );
        anyhow::ensure!(
            crate::syscall::flock_exclusive_nonblocking(dir.as_fd()),
            "session recovery directory already has an owner"
        );
        Ok(Self {
            dir,
            name: name.into(),
        })
    }

    pub(super) fn write(&self, bytes: &[u8]) -> anyhow::Result<()> {
        crate::autotune::research::report_store::replace_private(&self.dir, &self.name, bytes)
    }

    pub(super) fn clear(&self) -> std::io::Result<()> {
        match crate::syscall::remove_file_at(self.dir.as_fd(), &self.name) {
            Ok(()) => self.dir.sync_all(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }
}
