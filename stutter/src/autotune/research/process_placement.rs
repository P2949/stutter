//! PLAN.md 7.1: the cgroup a game ran in and the Steam runtime it ran on, read from the process.
use std::{io::Read, path::Path};

use serde::{Deserialize, Serialize};

const LIMIT: u64 = 1024 * 1024;

/// What was readable; an absent field was not established, never "none".
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessPlacement {
    /// The unified cgroup path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cgroup: Option<String>,
    /// The Steam Linux Runtime directory Steam named for this launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_runtime: Option<String>,
}

impl ProcessPlacement {
    pub fn is_empty(&self) -> bool {
        self.cgroup.is_none() && self.steam_runtime.is_none()
    }

    pub fn read(proc_root: &Path, pid: u32) -> Self {
        let bounded = |name: &str| {
            let file = std::fs::File::open(proc_root.join(pid.to_string()).join(name)).ok()?;
            let mut bytes = Vec::new();
            file.take(LIMIT).read_to_end(&mut bytes).ok()?;
            Some(bytes)
        };
        Self {
            cgroup: bounded("cgroup").and_then(|bytes| unified_cgroup(&bytes)),
            steam_runtime: bounded("environ").and_then(|bytes| steam_runtime(&bytes)),
        }
    }
}

fn unified_cgroup(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let path = text.lines().find_map(|line| line.strip_prefix("0::"))?;
    Some(path.to_owned())
}

/// Only `STEAM_COMPAT_TOOL_PATHS` is looked at; nothing else of the environment is kept.
fn steam_runtime(environ: &[u8]) -> Option<String> {
    let paths = environ
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"STEAM_COMPAT_TOOL_PATHS="))?;
    std::str::from_utf8(paths)
        .ok()?
        .split(':')
        .find(|path| {
            Path::new(path)
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("SteamLinuxRuntime"))
        })
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_reads_the_cgroup_and_only_the_runtime_path() {
        let root = tempfile::tempdir().expect("proc root");
        let process = root.path().join("42");
        std::fs::create_dir(&process).expect("process");
        std::fs::write(process.join("cgroup"), "0::/user.slice/app-steam.scope\n").expect("cgroup");
        std::fs::write(
            process.join("environ"),
            "TOKEN=secret\0STEAM_COMPAT_TOOL_PATHS=/s/common/Proton:/s/common/SteamLinuxRuntime_sniper\0",
        )
        .expect("environ");

        let placement = ProcessPlacement::read(root.path(), 42);

        assert_eq!(
            placement.cgroup.as_deref(),
            Some("/user.slice/app-steam.scope")
        );
        assert_eq!(
            placement.steam_runtime.as_deref(),
            Some("/s/common/SteamLinuxRuntime_sniper")
        );
        assert!(!format!("{placement:?}").contains("secret"));
        assert!(ProcessPlacement::read(root.path(), 43).is_empty());
    }
}
