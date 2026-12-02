//! The CPUs the game may run on, as its whole process tree shows them (PLAN 3, D2). One `Cpus_allowed_list` of the main
//! process says nothing of the other threads and of the Wine and helper processes the game runs in; a separated load
//! must keep off the union of all of them, and so must the case's grading. Read from the kernel, without moving anything.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

/// The most threads read in one walk; a tree larger than this is not read, never partly read.
const MAX_TASKS: usize = 16_384;

fn allowed_of(status: &str) -> Option<Vec<u32>> {
    let list = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
    crate::topology::parse_cpu_list(list.trim()).ok()
}

fn parent_of(proc_root: &Path, pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    // After the command, which may hold spaces and parentheses: state, then the parent.
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(1)?.parse().ok()
}

/// The processes of the tree rooted at `game`, from the parent links of every process the kernel shows.
fn tree(proc_root: &Path, game: u32) -> Option<BTreeSet<u32>> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for entry in std::fs::read_dir(proc_root).ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if let Some(parent) = parent_of(proc_root, pid) {
            children.entry(parent).or_default().push(pid);
        }
    }
    Some(crate::process::procfs::descendants_of(game, &children))
}

/// The union of the allowed CPUs of every thread of the game and its descendants, as a sorted list, or `None` when the
/// game is not readable or the tree is too large to read whole.
pub fn tree_allowed_cpus(proc_root: &Path, game: u32) -> Option<Vec<u32>> {
    let processes = tree(proc_root, game)?;
    let mut union = BTreeSet::new();
    let mut tasks = 0;
    for pid in processes {
        let Ok(threads) = std::fs::read_dir(proc_root.join(pid.to_string()).join("task")) else {
            // Gone between the walk and the read: it holds no CPU now, unless it is the game itself.
            if pid == game {
                return None;
            }
            continue;
        };
        for thread in threads.flatten() {
            tasks += 1;
            if tasks > MAX_TASKS {
                return None;
            }
            let Ok(status) = std::fs::read_to_string(thread.path().join("status")) else {
                continue;
            };
            union.extend(allowed_of(&status)?);
        }
    }
    (!union.is_empty()).then(|| union.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(root: &Path, pid: u32, parent: u32, threads: &[(u32, &str)]) {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("stat"),
            format!("{pid} (wine (x) y) S {parent} 1 1 0\n"),
        )
        .unwrap();
        for (tid, cpus) in threads {
            let task = dir.join("task").join(tid.to_string());
            std::fs::create_dir_all(&task).unwrap();
            std::fs::write(
                task.join("status"),
                format!("Name:\tx\nCpus_allowed_list:\t{cpus}\n"),
            )
            .unwrap();
        }
    }

    #[test]
    fn every_thread_of_the_game_and_its_descendants_counts_and_nothing_else_does() {
        let root = tempfile::tempdir().unwrap();
        process(root.path(), 100, 1, &[(100, "0-3"), (101, "0-3")]);
        // A helper whose threads were moved elsewhere, and a grandchild with one thread on a sibling.
        process(root.path(), 200, 100, &[(200, "4-5")]);
        process(root.path(), 300, 200, &[(300, "6"), (301, "0")]);
        // Not of the tree: another process, and the game's parent.
        process(root.path(), 400, 1, &[(400, "7")]);
        process(root.path(), 1, 0, &[(1, "0-15")]);
        assert_eq!(
            tree_allowed_cpus(root.path(), 100),
            Some(vec![0, 1, 2, 3, 4, 5, 6])
        );
        assert_eq!(tree_allowed_cpus(root.path(), 400), Some(vec![7]));
    }

    #[test]
    fn an_unreadable_game_or_unreadable_affinity_is_unknown_not_empty() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(tree_allowed_cpus(root.path(), 100), None);
        process(root.path(), 100, 1, &[(100, "not a list")]);
        assert_eq!(tree_allowed_cpus(root.path(), 100), None);
    }
}
