//! Which directory the study root is, across reboots and copies.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt as _},
};

use serde::{Deserialize, Serialize};

/// Identity of the independently checked private study root, without exposing its path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudyRootIdentity {
    pub device: u64,
    pub inode: u64,
}

impl StudyRootIdentity {
    /// Whether `meta` could be this root as a later boot sees it: private, `uid`'s, the recorded inode. Not `device`,
    /// which btrfs renumbers at each mount. A snapshot passes too, so this is enough only to check something already
    /// done, whose contents are proven separately; see [`Self::is_certainly_root`] before acting.
    pub(crate) fn is_root_after_reboot(&self, meta: &std::fs::Metadata, uid: u32) -> bool {
        meta.is_dir() && meta.uid() == uid && meta.mode() & 0o077 == 0 && meta.ino() == self.inode
    }

    /// Whether `root` is this root and no copy of it. `filesystem` is what the record says the root was on; without
    /// it only an unchanged device number tells the two apart.
    pub(crate) fn is_certainly_root(
        &self,
        root: &File,
        uid: u32,
        filesystem: Option<u64>,
    ) -> anyhow::Result<bool> {
        let meta = root.metadata()?;
        Ok(self.is_root_after_reboot(&meta, uid)
            && self.same_place(
                filesystem,
                meta.dev(),
                crate::syscall::filesystem_id(root.as_fd())?,
            ))
    }

    fn same_place(&self, recorded: Option<u64>, device: u64, filesystem: u64) -> bool {
        match recorded {
            Some(recorded) => recorded == filesystem,
            None => self.device == device,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: StudyRootIdentity = StudyRootIdentity {
        device: 36,
        inode: 5_361_605,
    };

    #[test]
    fn a_remount_keeps_the_root_and_a_snapshot_with_the_same_inode_is_not_it() {
        // The same subvolume mounted again under another device number.
        assert!(ROOT.same_place(Some(0xa), 35, 0xa));
        // Another subvolume holding a copy: same inode, even the same device number.
        assert!(!ROOT.same_place(Some(0xa), 36, 0xb));
    }

    #[test]
    fn a_record_without_a_filesystem_is_certain_only_while_the_device_number_holds() {
        assert!(ROOT.same_place(None, 36, 0xa));
        assert!(!ROOT.same_place(None, 35, 0xa));
    }
}
