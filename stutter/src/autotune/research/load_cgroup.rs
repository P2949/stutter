//! The cgroup of one owned load: a child of the campaign's own delegated cgroup, holding only that load's workers, so
//! they are accounted and killed as one and a campaign without delegation starts none. No controller is enabled on it
//! and nothing else is ever moved. The service manager's own kill of the unit's cgroup covers the campaign dying.

use std::{
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

/// Every owned load's cgroup is named this way, which is what a load record is checked for.
pub const PREFIX: &str = "stutter-research-load-";

#[derive(Debug)]
pub(crate) enum LoadCgroup {
    Delegated {
        dir: PathBuf,
        /// Pins the exact kernel directory generation so a reused pathname cannot authorize cleanup.
        directory: std::fs::File,
        device: u64,
        inode: u64,
        /// Settled once; whether it was shown empty and removed. Never replaced by assigning to `self`, which would
        /// drop the old value and settle it again.
        settled: Option<bool>,
        phase: SettlePhase,
        /// Owned by a session's durable record: dropping it never removes the directory, because removal before the record
        /// has shown it empty is the ordering a crash must not be able to leave behind.
        recorded: bool,
    },
    /// A cgroup whose emptiness was durably recorded and whose directory is gone: its removal finished before the record
    /// was cleared.
    Removed,
    /// Tests do not move processes between cgroups.
    #[cfg(test)]
    Fixture,
}

/// How far settling a cgroup has durably got. Removal is only ever attempted from `Emptied`, so a restart that finds the
/// directory gone can tell a removal that finished from a cgroup that was never shown empty.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum SettlePhase {
    #[default]
    Active,
    Requested,
    Emptied,
}

/// Durable exact-generation identity used by the session recovery journal.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CgroupIdentity {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
    #[serde(default)]
    pub phase: SettlePhase,
}

/// This process's cgroup in the unified hierarchy.
fn own() -> Option<PathBuf> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/')))
}

impl LoadCgroup {
    /// A new child of this process's cgroup. Refused unless this process may create it, which needs delegation.
    pub(crate) fn create() -> Result<Self, &'static str> {
        #[cfg(test)]
        {
            Ok(Self::Fixture)
        }
        #[cfg(not(test))]
        {
            let parent = own().ok_or(NOT_DELEGATED)?;
            // What an earlier load left occupied is found from the kernel itself, across restarts of this process.
            if occupied(&parent) {
                return Err("OwnedLoadCleanupUnresolved");
            }
            Self::under(&parent)
        }
    }

    pub(crate) fn under(parent: &Path) -> Result<Self, &'static str> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let name = format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let dir = parent.join(&name);
        std::fs::create_dir(&dir).map_err(|_| NOT_DELEGATED)?;
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&dir)
            .map_err(|_| NOT_DELEGATED)?;
        use std::os::unix::fs::MetadataExt;
        let metadata = directory.metadata().map_err(|_| NOT_DELEGATED)?;
        Ok(Self::Delegated {
            dir,
            directory,
            device: metadata.dev(),
            inode: metadata.ino(),
            settled: None,
            phase: SettlePhase::Active,
            recorded: false,
        })
    }

    /// Hand this cgroup to a durable record: from now on only the record-ordered settlement removes it.
    pub(crate) fn recorded(mut self) -> Self {
        if let Self::Delegated { recorded, .. } = &mut self {
            *recorded = true;
        }
        self
    }

    pub(crate) fn confine_before_exec(
        &self,
        command: &mut std::process::Command,
    ) -> Result<(), &'static str> {
        use std::os::unix::fs::OpenOptionsExt;
        match self {
            Self::Delegated { directory, .. } => {
                let procs = std::fs::OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .open(format!(
                        "/proc/self/fd/{}/cgroup.procs",
                        std::os::fd::AsRawFd::as_raw_fd(directory)
                    ))
                    .map_err(|_| NOT_DELEGATED)?;
                crate::syscall::enter_cgroup_before_exec(command, procs);
                Ok(())
            }
            Self::Removed => Err(NOT_DELEGATED),
            #[cfg(test)]
            Self::Fixture => Ok(()),
        }
    }

    /// The (device, inode) of the parent directory the cgroup was made under, read now (the parent outlives the load).
    pub(crate) fn parent_identity(&self) -> Option<(u64, u64)> {
        use std::os::unix::fs::MetadataExt;
        match self {
            Self::Delegated { dir, .. } => {
                let metadata = std::fs::metadata(dir.parent()?).ok()?;
                Some((metadata.dev(), metadata.ino()))
            }
            _ => None,
        }
    }

    /// The parent as `/proc/<pid>/cgroup` shows it; empty when there is none to show.
    pub(crate) fn parent_shown(&self) -> String {
        match self {
            Self::Delegated { dir, .. } => dir
                .parent()
                .and_then(|parent| parent.strip_prefix("/sys/fs/cgroup").ok())
                .map_or_else(String::new, |parent| format!("/{}", parent.display())),
            Self::Removed => String::new(),
            #[cfg(test)]
            Self::Fixture => "/fixture".to_owned(),
        }
    }

    /// Check the exact kernel membership after spawn before admitting the worker.
    pub(crate) fn verify_member(&self, pid: u32) -> Result<String, &'static str> {
        match self {
            Self::Delegated {
                dir, device, inode, ..
            } => std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
                .ok()
                .and_then(|text| {
                    text.lines()
                        .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
                })
                .filter(|shown| {
                    let path = Path::new("/sys/fs/cgroup").join(shown.trim_start_matches('/'));
                    path == *dir && same_generation(&path, *device, *inode)
                })
                .ok_or("OwnedLoadCgroupNotEffective"),
            Self::Removed => Err("OwnedLoadCgroupNotEffective"),
            #[cfg(test)]
            Self::Fixture => Ok(format!("/fixture/{PREFIX}0")),
        }
    }

    pub(crate) fn identity(&self) -> Option<CgroupIdentity> {
        match self {
            Self::Delegated {
                dir,
                device,
                inode,
                phase,
                ..
            } => Some(CgroupIdentity {
                path: dir.clone(),
                device: *device,
                inode: *inode,
                phase: *phase,
            }),
            Self::Removed => None,
            #[cfg(test)]
            Self::Fixture => None,
        }
    }

    pub(crate) fn recover(identity: &CgroupIdentity) -> Result<Self, &'static str> {
        Self::recover_at(identity, &own().ok_or("OwnedLoadCleanupUnresolved")?)
    }

    pub(crate) fn recover_at(
        identity: &CgroupIdentity,
        parent: &Path,
    ) -> Result<Self, &'static str> {
        use std::os::unix::fs::OpenOptionsExt;
        if identity.path.parent() != Some(parent)
            || !identity
                .path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(PREFIX))
        {
            return Err("OwnedLoadCleanupUnresolved");
        }
        let directory = match std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&identity.path)
        {
            Ok(directory) => directory,
            // Gone: that is a finished removal only when the record had durably shown the group empty before it was removed,
            // and the parent it lived in is still there to say the name is free. A group never shown empty, or one that cannot
            // be told from a vanished parent, is not settled.
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && identity.phase == SettlePhase::Emptied
                    && parent.is_dir() =>
            {
                return Ok(Self::Removed);
            }
            Err(_) => return Err("OwnedLoadCleanupUnresolved"),
        };
        use std::os::unix::fs::MetadataExt;
        let metadata = directory
            .metadata()
            .map_err(|_| "OwnedLoadCleanupUnresolved")?;
        if (metadata.dev(), metadata.ino()) != (identity.device, identity.inode) {
            return Err("OwnedLoadCleanupUnresolved");
        }
        Ok(Self::Delegated {
            dir: identity.path.clone(),
            directory,
            device: identity.device,
            inode: identity.inode,
            settled: None,
            phase: identity.phase,
            recorded: true,
        })
    }
}

const NOT_DELEGATED: &str = "OwnedLoadNoDelegatedCgroup";

fn same_generation(dir: &Path, device: u64, inode: u64) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(dir).is_ok_and(|metadata| {
        metadata.is_dir() && metadata.dev() == device && metadata.ino() == inode
    })
}

/// How long the killed members of a load's cgroup may take to leave it.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a load cgroup under `parent` still has a process in it, or cannot be read to say it has none.
fn occupied(parent: &Path) -> bool {
    std::fs::read_dir(parent).map_or(true, |mut entries| {
        entries.any(|entry| match entry {
            Ok(entry) => entry.file_name().to_string_lossy().starts_with(PREFIX),
            Err(_) => true,
        })
    })
}

impl LoadCgroup {
    /// Kill whatever is inside, wait until the kernel lists nothing there and remove the cgroup. `true` only when it is
    /// shown empty and is gone: a compiler a worker started is as much the load as the worker. A session that keeps a durable
    /// record runs the three steps itself and writes the record between them.
    pub(crate) fn settle(&mut self) -> bool {
        if let Self::Delegated {
            settled: Some(done),
            ..
        } = self
        {
            return *done;
        }
        self.begin_settle() && self.kill_until_empty() && self.remove()
    }

    /// Step one: the exact generation is still the one that was made, and settlement is requested.
    pub(crate) fn begin_settle(&mut self) -> bool {
        let Self::Delegated {
            dir,
            device,
            inode,
            settled,
            phase,
            ..
        } = self
        else {
            return true;
        };
        if let Some(done) = *settled {
            return done;
        }
        if !same_generation(dir, *device, *inode) {
            log::warn!("owned load cgroup generation changed; refusing cleanup by pathname");
            *settled = Some(false);
            return false;
        }
        if *phase == SettlePhase::Active {
            *phase = SettlePhase::Requested;
        }
        true
    }

    /// Step two: everything in the group is killed and the kernel shows it hierarchically empty. Only then is it `Emptied`.
    pub(crate) fn kill_until_empty(&mut self) -> bool {
        use std::os::unix::fs::OpenOptionsExt;
        let Self::Delegated {
            dir,
            directory,
            settled,
            phase,
            ..
        } = self
        else {
            return true;
        };
        if let Some(done) = *settled {
            return done;
        }
        let control = format!(
            "/proc/self/fd/{}/cgroup.kill",
            std::os::fd::AsRawFd::as_raw_fd(directory)
        );
        let killed = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(control)
            .and_then(|mut file| std::io::Write::write_all(&mut file, b"1"))
            .is_ok();
        if !killed {
            *settled = Some(false);
            return false;
        }
        let deadline = std::time::Instant::now() + SETTLE;
        let empty = loop {
            match crate::process::cgroup::members(dir) {
                Ok(members) if members.trim().is_empty() && !populated(directory) => break true,
                _ if std::time::Instant::now() >= deadline => break false,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        if !empty {
            log::warn!("owned load cgroup {} was not shown empty", dir.display());
            *settled = Some(false);
            return false;
        }
        *phase = SettlePhase::Emptied;
        true
    }

    /// Step three: remove the directory, which is only attempted from `Emptied`.
    pub(crate) fn remove(&mut self) -> bool {
        let Self::Delegated {
            dir,
            device,
            inode,
            settled,
            phase,
            ..
        } = self
        else {
            return true;
        };
        if let Some(done) = *settled {
            return done;
        }
        // The kernel's own files go with the directory.
        let done = *phase == SettlePhase::Emptied
            && same_generation(dir, *device, *inode)
            && std::fs::remove_dir(&dir).is_ok();
        if !done {
            log::warn!("owned load cgroup {} was not removed", dir.display());
        }
        *settled = Some(done);
        done
    }
}

/// cgroup.procs omits nested groups; cgroup.events reports hierarchical population.
fn populated(directory: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    let path = format!("/proc/self/fd/{}/cgroup.events", directory.as_raw_fd());
    std::fs::read_to_string(path).ok().and_then(|text| {
        text.lines().find_map(|line| {
            line.strip_prefix("populated ")
                .and_then(|v| v.parse::<u8>().ok())
        })
    }) != Some(0)
}

impl Drop for LoadCgroup {
    fn drop(&mut self) {
        // A group owned by a durable record is settled in the record's order or left for the record to recover.
        if matches!(self, Self::Delegated { recorded: true, .. }) {
            return;
        }
        self.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires a caller-owned delegated user scope"]
    fn owned_child_observes_its_cgroup_in_its_first_command() {
        let parent = own().expect("unified cgroup hierarchy");
        let mut group = LoadCgroup::under(&parent).expect("delegated user scope");
        let LoadCgroup::Delegated { dir, .. } = &group else {
            unreachable!("under creates a delegated child");
        };
        let expected = format!(
            "0::/{}",
            dir.strip_prefix("/sys/fs/cgroup").unwrap().display()
        );
        let mut child = std::process::Command::new("sh");
        child.args([
            "-c",
            "test \"$(cat /proc/self/cgroup)\" = \"$1\"",
            "sh",
            &expected,
        ]);
        group.confine_before_exec(&mut child).unwrap();
        assert!(child.status().unwrap().success());
        assert!(group.settle());
    }

    #[test]
    #[ignore = "requires a caller-owned delegated user scope"]
    fn an_interrupted_owned_child_is_recovered_by_its_exact_cgroup_generation() {
        let parent = own().expect("unified cgroup hierarchy");
        let group = LoadCgroup::under(&parent).expect("delegated user scope");
        let identity = group.identity().expect("kernel cgroup identity");
        let mut child = std::process::Command::new("sh");
        child.args(["-c", "exec sleep 30"]);
        group.confine_before_exec(&mut child).unwrap();
        let mut child = child.spawn().unwrap();
        group.verify_member(child.id()).unwrap();
        // Simulate the controller disappearing while its durable record survives.
        std::mem::forget(group);
        let mut recovered = LoadCgroup::recover(&identity).expect("recorded generation");
        assert!(
            recovered.settle(),
            "the kernel showed the owned group empty and removed"
        );
        let _ = child.wait();
        assert!(!identity.path.exists());
    }

    #[test]
    fn a_load_cgroup_is_a_new_named_child_and_refused_where_it_cannot_be_made() {
        let parent = tempfile::tempdir().unwrap();
        let first = LoadCgroup::under(parent.path()).unwrap();
        let second = LoadCgroup::under(parent.path()).unwrap();
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 2);
        // A plain directory is not a cgroup: the kernel never shows the process inside it.
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        assert_eq!(
            first.verify_member(child.id()),
            Err("OwnedLoadCgroupNotEffective")
        );
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            first.verify_member(std::process::id()),
            Err("OwnedLoadCgroupNotEffective")
        );
        assert!(own().is_some_and(|dir| dir.starts_with("/sys/fs/cgroup")));
        assert!(matches!(
            LoadCgroup::under(&parent.path().join("absent")),
            Err("OwnedLoadNoDelegatedCgroup")
        ));
        drop(second);
    }

    #[test]
    fn a_cgroup_not_shown_empty_is_unresolved_and_found_again() {
        let parent = tempfile::tempdir().unwrap();
        let mut load = LoadCgroup::under(parent.path()).unwrap();
        // A plain directory has no member list: it cannot be shown empty, so it is not settled.
        let name = std::fs::read_dir(parent.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        std::fs::write(name.join("cgroup.procs"), "4242\n").unwrap();
        assert!(occupied(parent.path()), "found from the directory itself");
        assert!(!load.settle());
        assert!(!load.settle(), "the answer stands");
        std::fs::write(name.join("cgroup.procs"), "").unwrap();
        assert!(
            occupied(parent.path()),
            "an empty unrecorded group still blocks admission"
        );
    }

    #[test]
    fn an_interrupted_unrecorded_cgroup_is_preserved_and_blocks_admission() {
        let parent = tempfile::tempdir().unwrap();
        let group = LoadCgroup::under(parent.path()).unwrap();
        let dir = match &group {
            LoadCgroup::Delegated { dir, .. } => dir.clone(),
            #[cfg(test)]
            LoadCgroup::Fixture | LoadCgroup::Removed => unreachable!(),
        };
        // Model termination after mkdir but before the recovery record can persist its inode.
        std::mem::forget(group);
        assert!(dir.exists());
        assert!(occupied(parent.path()));
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_replaced_cgroup_path_cannot_authorize_cleanup() {
        let parent = tempfile::tempdir().unwrap();
        let mut load = LoadCgroup::under(parent.path()).unwrap();
        let dir = match &load {
            LoadCgroup::Delegated { dir, .. } => dir.clone(),
            #[cfg(test)]
            LoadCgroup::Fixture | LoadCgroup::Removed => unreachable!(),
        };
        let displaced = parent.path().join("displaced-owned-generation");
        std::fs::rename(&dir, &displaced).unwrap();
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("marker"), "preserve").unwrap();
        assert!(!load.settle());
        assert_eq!(
            std::fs::read_to_string(dir.join("marker")).unwrap(),
            "preserve"
        );
        assert!(displaced.exists());
    }

    #[test]
    fn recovery_refuses_a_replaced_cgroup_generation_without_touching_it() {
        use std::os::unix::fs::MetadataExt;

        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join(format!("{PREFIX}recovery-fixture"));
        std::fs::create_dir(&path).unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = CgroupIdentity {
            path: path.clone(),
            device: metadata.dev(),
            inode: metadata.ino(),
            phase: SettlePhase::Active,
        };
        let recovered = LoadCgroup::recover_at(&identity, parent.path()).unwrap();
        std::mem::forget(recovered);

        let displaced = parent.path().join("displaced-recovery-generation");
        std::fs::rename(&path, &displaced).unwrap();
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("marker"), b"foreign").unwrap();
        assert_eq!(
            LoadCgroup::recover_at(&identity, parent.path()).err(),
            Some("OwnedLoadCleanupUnresolved")
        );
        assert_eq!(std::fs::read(path.join("marker")).unwrap(), b"foreign");
        assert!(displaced.exists());
    }
}
