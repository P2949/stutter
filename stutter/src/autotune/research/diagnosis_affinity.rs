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

/// What reading something of a process showed: its content, that it was gone (the process exited, which holds no CPU now),
/// or that it could not be read and nothing is known of it.
enum Read<T> {
    Got(T),
    Gone,
    Unknown,
}

fn read_of(path: &Path) -> Read<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Read::Got(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Read::Gone,
        Err(_) => Read::Unknown,
    }
}

fn parent_of(proc_root: &Path, pid: u32) -> Read<u32> {
    let stat = match read_of(&proc_root.join(pid.to_string()).join("stat")) {
        Read::Got(stat) => stat,
        Read::Gone => return Read::Gone,
        Read::Unknown => return Read::Unknown,
    };
    // After the command, which may hold spaces and parentheses: state, then the parent.
    let Some((_, after)) = stat.rsplit_once(')') else {
        return Read::Unknown;
    };
    match after
        .split_whitespace()
        .nth(1)
        .and_then(|text| text.parse().ok())
    {
        Some(parent) => Read::Got(parent),
        None => Read::Unknown,
    }
}

/// The processes of the tree rooted at `game`, from the parent links of every process the kernel shows.
fn tree(proc_root: &Path, game: u32) -> Option<BTreeSet<u32>> {
    let mut children: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for entry in std::fs::read_dir(proc_root).ok()? {
        // An entry the directory cannot show leaves a process unaccounted for: the tree is not known.
        let entry = entry.ok()?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        match parent_of(proc_root, pid) {
            Read::Got(parent) => children.entry(parent).or_default().push(pid),
            // Exited since the directory was listed: it is no part of the tree now.
            Read::Gone => {}
            // A process whose parent cannot be read may be a descendant: the tree is not known.
            Read::Unknown => return None,
        }
    }
    Some(crate::process::procfs::descendants_of(game, &children))
}

/// The union of the allowed CPUs of every thread of the game and its descendants, as a sorted list, or `None` when anything
/// of the tree cannot be read whole: the game, a process of the tree, a thread of it that has not exited, or a tree that
/// changed while it was read. A smaller union from a partial read could pass for a separation that is not there.
pub fn tree_allowed_cpus(proc_root: &Path, game: u32) -> Option<Vec<u32>> {
    let first = snapshot(proc_root, game)?;
    // The same tree read twice: a descendant started, a thread moved or one that exited between the reads is no stable
    // snapshot.
    (snapshot(proc_root, game)? == first).then_some(first)
}

fn snapshot(proc_root: &Path, game: u32) -> Option<Vec<u32>> {
    let processes = tree(proc_root, game)?;
    let mut union = BTreeSet::new();
    let mut tasks = 0;
    for pid in processes {
        let threads = match std::fs::read_dir(proc_root.join(pid.to_string()).join("task")) {
            Ok(threads) => threads,
            // Exited between the walk and the read: it holds no CPU now, unless it is the game itself.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound && pid != game => continue,
            Err(_) => return None,
        };
        for thread in threads {
            let thread = thread.ok()?;
            tasks += 1;
            if tasks > MAX_TASKS {
                return None;
            }
            match read_of(&thread.path().join("status")) {
                Read::Got(status) => union.extend(allowed_of(&status)?),
                Read::Gone => {}
                Read::Unknown => return None,
            }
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

#[cfg(test)]
mod unreadable_tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn tree_of(root: &Path) {
        for (pid, parent, cpus) in [(100u32, 1u32, "0-1"), (200, 100, "4-5")] {
            let task = root
                .join(pid.to_string())
                .join("task")
                .join(pid.to_string());
            std::fs::create_dir_all(&task).unwrap();
            std::fs::write(
                root.join(pid.to_string()).join("stat"),
                format!("{pid} (x) S {parent} 1 1 0\n"),
            )
            .unwrap();
            std::fs::write(task.join("status"), format!("Cpus_allowed_list:\t{cpus}\n")).unwrap();
        }
    }

    #[test]
    fn a_thread_that_exited_is_gone_but_one_that_cannot_be_read_leaves_the_tree_unknown() {
        let root = tempfile::tempdir().unwrap();
        tree_of(root.path());
        // A thread directory without its status has exited: the union is what remains.
        std::fs::create_dir_all(root.path().join("200/task/201")).unwrap();
        assert_eq!(tree_allowed_cpus(root.path(), 100), Some(vec![0, 1, 4, 5]));
        // A thread whose status exists but cannot be opened is not an exited one (skipped only when running unprivileged).
        let status = root.path().join("200/task/200/status");
        std::fs::set_permissions(&status, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_to_string(&status).is_err() {
            assert_eq!(tree_allowed_cpus(root.path(), 100), None);
        }
        std::fs::set_permissions(&status, std::fs::Permissions::from_mode(0o600)).unwrap();
        // A process of the tree whose parent link is unreadable may be a descendant: unknown.
        let stat = root.path().join("200/stat");
        std::fs::write(&stat, "garbage\n").unwrap();
        assert_eq!(tree_allowed_cpus(root.path(), 100), None);
    }
}
