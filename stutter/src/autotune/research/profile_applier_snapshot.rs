//! The durable records beside a study settings file: the snapshot of the original bytes and the marker of every file
//! this application may leave, which together make a crash recoverable.

use std::{
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use super::{MAX_SETTINGS_BYTES, Refusal, StudySettingsFile};

impl StudySettingsFile {
    /// The durable copy of the original bytes, written before any edit and removed only after a
    /// proven restore. Its existence means the settings may still be edited.
    pub(super) fn snapshot_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".stutter-original");
        self.path.with_file_name(name)
    }

    /// Durably record the original bytes (private, new, fsynced with its directory).
    pub(super) fn write_snapshot(&self, original: &[u8]) -> Result<(), Refusal> {
        match self.publish_beside(&self.snapshot_path(), original) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(Refusal::RecoveryPending)
            }
            Err(_) => Err(Refusal::Io),
        }
    }

    /// A record beside the settings appears whole or not at all, so a crash while writing it never leaves a cut
    /// snapshot or marker that recovery could neither use nor remove.
    fn publish_beside(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        let invalid = || std::io::Error::from(std::io::ErrorKind::InvalidInput);
        let directory = std::fs::File::open(path.parent().ok_or_else(invalid)?)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        let temporary = format!(".{name}.tmp");
        super::super::atomic_recovery::remove_uncommitted_replace_temp(
            &directory,
            &temporary,
            self.owner_uid,
            MAX_SETTINGS_BYTES,
        )
        .map_err(std::io::Error::other)?;
        super::super::atomic_recovery::publish_exclusive(&directory, &temporary, name, bytes)
    }

    /// The durable hash of the bytes this application writes, recorded before the edit: after a crash
    /// it tells the bytes we wrote from bytes something else wrote.
    pub(super) fn marker_path(&self) -> PathBuf {
        let mut name = self
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_default();
        name.push(".stutter-applied");
        self.path.with_file_name(name)
    }

    pub(super) fn write_marker(&self, applied: &[&[u8]]) -> Result<(), Refusal> {
        let path = self.marker_path();
        let hashes: String = applied
            .iter()
            .map(|bytes| stutter_core::hash::sha256_hex(bytes))
            .collect();
        self.publish_beside(&path, hashes.as_bytes())
            .map_err(|_| Refusal::Io)
    }

    pub(super) fn read_marker(&self) -> Option<Vec<String>> {
        use std::io::Read;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.marker_path())
            .ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file()
            || meta.uid() != self.owner_uid
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || (meta.len() != 64 && meta.len() != 128)
        {
            return None;
        }
        let mut text = String::new();
        file.take(129).read_to_string(&mut text).ok()?;
        ((text.len() == 64 || text.len() == 128)
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| {
            text.as_bytes()
                .chunks(64)
                .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
                .collect()
        })
    }

    pub(super) fn remove_snapshot(&self) -> Result<(), Refusal> {
        let path = self.snapshot_path();
        match std::fs::symlink_metadata(self.marker_path()) {
            Ok(_) => {
                if self.read_marker().is_none() {
                    return Err(Refusal::UnsafeFile);
                }
                std::fs::remove_file(self.marker_path()).map_err(|_| Refusal::Io)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Refusal::Io),
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            // Already removed by an earlier, proven restore: removing it again is a success.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(Refusal::Io),
        }
        std::fs::File::open(path.parent().unwrap_or(Path::new(".")))
            .and_then(|dir| dir.sync_all())
            .map_err(|_| Refusal::Io)
    }

    pub(super) fn read_snapshot(&self) -> Result<Option<Vec<u8>>, Refusal> {
        use std::io::Read;
        let path = self.snapshot_path();
        let file = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Refusal::Io),
        };
        let meta = file.metadata().map_err(|_| Refusal::Io)?;
        if !meta.is_file()
            || meta.uid() != self.owner_uid
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || meta.len() > MAX_SETTINGS_BYTES
        {
            return Err(Refusal::UnsafeFile);
        }
        let mut bytes = Vec::new();
        file.take(MAX_SETTINGS_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Refusal::Io)?;
        Ok(Some(bytes))
    }
}
