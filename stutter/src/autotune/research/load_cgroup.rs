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
            Self::under(&own().ok_or(NOT_DELEGATED)?)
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
        Ok(Self::Delegated { dir, name })
    }

    /// Move the worker `pid` in, and give the cgroup the kernel then shows for it.
    pub(super) fn place(&self, pid: u32) -> Result<String, &'static str> {
        match self {
            Self::Delegated { dir, name } => {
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

impl Drop for LoadCgroup {
    /// Kill whatever is still inside and remove it. The workers are normally already reaped.
    fn drop(&mut self) {
        let dir = match self {
            Self::Delegated { dir, .. } => dir,
            #[cfg(test)]
            Self::Fixture => return,
        };
        let _ = std::fs::write(dir.join("cgroup.kill"), "1");
        // A killed process leaves the cgroup when it is reaped; give that a moment.
        for _ in 0..50 {
            if std::fs::remove_dir(&*dir).is_ok() || !dir.exists() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        log::warn!("owned load cgroup {} was not removed", dir.display());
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
}
