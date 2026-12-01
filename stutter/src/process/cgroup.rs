//! Cgroup traversal helpers for process discovery.
//!
//! Owns recursive cgroup PID collection. Does not own procfs task scanning, classification,
//! target snapshots, or tree rendering.

use std::{collections::BTreeSet, fs, path::Path};

pub fn collect_cgroup_pids_at(cgroup_path: &Path, pids: &mut BTreeSet<u32>) {
    let procs = cgroup_path.join("cgroup.procs");
    let threads = cgroup_path.join("cgroup.threads");

    let mut read_list = |file: &Path| {
        if let Ok(content) = fs::read_to_string(file) {
            for line in content.lines() {
                if let Ok(pid) = line.trim().parse::<u32>() {
                    pids.insert(pid);
                }
            }
        }
    };

    read_list(&procs);
    read_list(&threads);

    if let Ok(entries) = fs::read_dir(cgroup_path) {
        for entry in entries.flatten() {
            if let Ok(file_type) = entry.file_type()
                && file_type.is_dir()
            {
                collect_cgroup_pids_at(&entry.path(), pids);
            }
        }
    }
}

/// Move `pid` into the cgroup at `dir`. Only a process this one started is moved: the one task movement research does,
/// for the workers of its own bounded load.
pub fn move_own_child_into(dir: &Path, pid: u32) -> std::io::Result<()> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // After the parenthesised command name come the state and then the parent.
    let parent = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(1))
        .and_then(|field| field.parse::<u32>().ok());
    if parent != Some(std::process::id()) {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    fs::write(dir.join("cgroup.procs"), pid.to_string())
}

/// The members the kernel lists in the cgroup at `dir`, as it writes them. Read only.
pub fn members(dir: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(dir.join("cgroup.procs"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_child_of_this_process_is_moved() {
        let dir = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        move_own_child_into(dir.path(), child.id()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("cgroup.procs")).unwrap(),
            child.id().to_string()
        );
        for stranger in [1, std::process::id()] {
            assert_eq!(
                move_own_child_into(dir.path(), stranger)
                    .unwrap_err()
                    .kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}
