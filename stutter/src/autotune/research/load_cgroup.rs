//! The cgroup of one owned load: a child of the campaign's own delegated cgroup, holding only that load's workers, so
//! they are accounted and killed as one and a campaign without delegation starts none. No controller is enabled on it
//! and nothing else is ever moved. The service manager's own kill of the unit's cgroup covers the campaign dying.

use std::path::{Path, PathBuf};

/// Every owned load's cgroup is named this way, which is what a load record is checked for.
pub const PREFIX: &str = "stutter-research-load-";

#[derive(Debug)]
pub(super) enum LoadCgroup {
    Delegated {
        dir: PathBuf,
        name: String,
        /// Settled once; whether it was shown empty and removed. Never replaced by assigning to `self`, which would
        /// drop the old value and settle it again.
        settled: Option<bool>,
    },
    /// Tests do not move processes between cgroups.
    #[cfg(test)]
    Fixture,
}

/// This process's cgroup in the unified hierarchy.
fn own() -> Option<PathBuf> {
    let text = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let relative = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(Path::new("/sys/fs/cgroup").join(relative.trim_start_matches('/')))
}

impl LoadCgroup {
    /// A new child of this process's cgroup. Refused unless this process may create it, which needs delegation.
    pub(super) fn create() -> Result<Self, &'static str> {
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

    pub(super) fn under(parent: &Path) -> Result<Self, &'static str> {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let name = format!(
            "{PREFIX}{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let dir = parent.join(&name);
        std::fs::create_dir(&dir).map_err(|_| NOT_DELEGATED)?;
        Ok(Self::Delegated {
            dir,
            name,
            settled: None,
        })
    }

    /// Move the worker `pid` in, and give the cgroup the kernel then shows for it.
    pub(super) fn place(&self, pid: u32) -> Result<String, &'static str> {
        match self {
            Self::Delegated { dir, name, .. } => {
                crate::process::cgroup::move_own_child_into(dir, pid).map_err(|_| NOT_DELEGATED)?;
                std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
                    .ok()
                    .and_then(|text| {
                        text.lines()
                            .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
                    })
                    .filter(|shown| shown.ends_with(name))
                    .ok_or("OwnedLoadCgroupNotEffective")
            }
            #[cfg(test)]
            Self::Fixture => Ok(format!("/fixture/{PREFIX}0")),
        }
    }
}

const NOT_DELEGATED: &str = "OwnedLoadNoDelegatedCgroup";

/// How long the killed members of a load's cgroup may take to leave it.
const SETTLE: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a load cgroup under `parent` still has a process in it, or cannot be read to say it has none.
fn occupied(parent: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return true;
    };
    entries.flatten().any(|entry| {
        entry.file_name().to_string_lossy().starts_with(PREFIX)
            && crate::process::cgroup::members(&entry.path())
                .map_or(true, |members| !members.trim().is_empty())
    })
}

impl LoadCgroup {
    /// Kill whatever is inside, wait until the kernel lists nothing there and remove the cgroup. `true` only when it is
    /// shown empty and is gone: a compiler a worker started is as much the load as the worker.
    pub(super) fn settle(&mut self) -> bool {
        let (dir, settled) = match self {
            Self::Delegated { dir, settled, .. } => (dir.clone(), settled),
            #[cfg(test)]
            Self::Fixture => return true,
        };
        if let Some(done) = *settled {
            return done;
        }
        let _ = std::fs::write(dir.join("cgroup.kill"), "1");
        let deadline = std::time::Instant::now() + SETTLE;
        let empty = loop {
            match crate::process::cgroup::members(&dir) {
                Ok(members) if members.trim().is_empty() => break true,
                _ if std::time::Instant::now() >= deadline => break false,
                _ => std::thread::sleep(std::time::Duration::from_millis(10)),
            }
        };
        let done = empty && {
            // The kernel's own files go with the directory.
            std::fs::remove_dir(&dir).is_ok() || !dir.exists()
        };
        if !done {
            log::warn!(
                "owned load cgroup {} was not shown empty and removed",
                dir.display()
            );
        }
        *settled = Some(done);
        done
    }
}

impl Drop for LoadCgroup {
    fn drop(&mut self) {
        self.settle();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(first.place(child.id()), Err("OwnedLoadCgroupNotEffective"));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(
            first.place(std::process::id()),
            Err("OwnedLoadNoDelegatedCgroup")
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
        assert!(!occupied(parent.path()));
    }
}
