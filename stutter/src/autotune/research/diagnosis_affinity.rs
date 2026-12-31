//! The CPUs the game may run on, as its whole process tree shows them (PLAN 3, D2). One `Cpus_allowed_list` of the main
//! process says nothing of the other threads and of the Wine and helper processes the game runs in; a separated load
//! must keep off the union of all of them, and so must the case's grading. Read from the kernel, without moving anything.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use serde::Serialize;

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
#[cfg(test)]
fn tree_allowed_cpus(proc_root: &Path, game: u32) -> Option<Vec<u32>> {
    tree_affinity_generation(proc_root, game).map(|(cpus, _)| cpus)
}

/// A stable tree-generation and per-thread affinity identity for one observation. Keeping this digest
/// alongside the union lets a later D2 replay reject a thread/process replacement even when the CPU
/// union happens to stay the same.
pub fn tree_affinity_generation(proc_root: &Path, game: u32) -> Option<(Vec<u32>, String)> {
    let first = snapshot(proc_root, game)?;
    (snapshot(proc_root, game)? == first).then(|| {
        let cpus = first.cpus();
        let bytes = serde_json::to_vec(&first).ok()?;
        Some((cpus, stutter_core::hash::sha256_hex(&bytes)))
    })?
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct TaskAffinity {
    pid: u32,
    process_start_ticks: u64,
    tid: u32,
    thread_start_ticks: u64,
    cpus: Vec<u32>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct AffinitySnapshot(Vec<TaskAffinity>);

impl AffinitySnapshot {
    fn cpus(&self) -> Vec<u32> {
        self.0
            .iter()
            .flat_map(|task| task.cpus.iter().copied())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }
}

fn start_ticks(path: &Path) -> Read<u64> {
    match read_of(path) {
        Read::Got(stat) => crate::process::snapshot::parse_proc_stat_starttime(&stat)
            .filter(|ticks| *ticks > 0)
            .map_or(Read::Unknown, Read::Got),
        Read::Gone => Read::Gone,
        Read::Unknown => Read::Unknown,
    }
}

fn snapshot(proc_root: &Path, game: u32) -> Option<AffinitySnapshot> {
    let processes = tree(proc_root, game)?;
    let mut tasks = Vec::new();
    let mut scanned = 0;
    for pid in processes {
        let process = proc_root.join(pid.to_string());
        let process_stat = process.join("stat");
        let process_start_ticks = match start_ticks(&process_stat) {
            Read::Got(ticks) => ticks,
            Read::Gone if pid != game => continue,
            Read::Gone | Read::Unknown => return None,
        };
        let threads = std::fs::read_dir(process.join("task")).ok()?;
        for thread in threads {
            let thread = thread.ok()?;
            scanned += 1;
            if scanned > MAX_TASKS {
                return None;
            }
            let tid = thread.file_name().to_str()?.parse().ok()?;
            let thread_stat = thread.path().join("stat");
            let thread_start_ticks = match start_ticks(&thread_stat) {
                Read::Got(ticks) => ticks,
                Read::Gone if tid != pid => continue,
                Read::Gone | Read::Unknown => return None,
            };
            let cpus = match read_of(&thread.path().join("status")) {
                Read::Got(status) => allowed_of(&status)?,
                Read::Gone if tid != pid && matches!(start_ticks(&thread_stat), Read::Gone) => {
                    continue;
                }
                Read::Gone | Read::Unknown => return None,
            };
            if cpus.is_empty()
                || !matches!(start_ticks(&thread_stat), Read::Got(ticks) if ticks == thread_start_ticks)
            {
                return None;
            }
            tasks.push(TaskAffinity {
                pid,
                process_start_ticks,
                tid,
                thread_start_ticks,
                cpus,
            });
        }
        if !matches!(start_ticks(&process_stat), Read::Got(ticks) if ticks == process_start_ticks) {
            return None;
        }
    }
    tasks.sort_unstable_by_key(|task| (task.pid, task.tid));
    tasks
        .iter()
        .any(|task| task.pid == game && task.tid == game)
        .then_some(AffinitySnapshot(tasks))
}

/// One thread and the CPUs it may run on.
#[derive(Clone, Debug, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ThreadAffinity {
    pub pid: stutter_core::ids::Pid,
    pub tid: stutter_core::ids::Tid,
    pub start_ticks: u64,
    pub cpus: Vec<u32>,
}

/// Every thread of the game's tree, or `None` when the tree cannot be read whole.
pub(crate) fn threads_of(proc_root: &Path, game: u32) -> Option<Vec<ThreadAffinity>> {
    Some(
        snapshot(proc_root, game)?
            .0
            .into_iter()
            .map(|task| ThreadAffinity {
                pid: stutter_core::ids::Pid::new(task.pid),
                tid: stutter_core::ids::Tid::new(task.tid),
                start_ticks: task.thread_start_ticks,
                cpus: task.cpus,
            })
            .collect(),
    )
}

/// When the thread started, or `None` when it is gone or cannot be read.
pub(crate) fn thread_start_ticks(proc_root: &Path, pid: u32, tid: u32) -> Option<u64> {
    let stat = proc_root
        .join(pid.to_string())
        .join("task")
        .join(tid.to_string())
        .join("stat");
    match start_ticks(&stat) {
        Read::Got(ticks) => Some(ticks),
        Read::Gone | Read::Unknown => None,
    }
}

/// Whether the thread that started at `start_ticks` is proved not to be there: its id is gone or names another
/// thread. One that cannot be read is not proved gone.
pub(crate) fn thread_replaced_or_gone(proc_root: &Path, pid: u32, tid: u32, start: u64) -> bool {
    let stat = proc_root
        .join(pid.to_string())
        .join("task")
        .join(tid.to_string())
        .join("stat");
    match start_ticks(&stat) {
        Read::Got(ticks) => ticks != start,
        Read::Gone => true,
        Read::Unknown => false,
    }
}

#[cfg(test)]
fn stat(pid: u32, parent: u32, start_ticks: u64) -> String {
    format!(
        "{pid} (wine (x) y) S {parent} {}{start_ticks} 0\n",
        "0 ".repeat(17)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(root: &Path, pid: u32, parent: u32, threads: &[(u32, &str)]) {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("stat"), stat(pid, parent, u64::from(pid))).unwrap();
        for (tid, cpus) in threads {
            let task = dir.join("task").join(tid.to_string());
            std::fs::create_dir_all(&task).unwrap();
            std::fs::write(task.join("stat"), stat(*tid, parent, u64::from(*tid))).unwrap();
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
    fn unchanged_cpu_union_does_not_hide_thread_affinity_or_generation_drift() {
        let root = tempfile::tempdir().unwrap();
        process(root.path(), 100, 1, &[(100, "0"), (101, "1")]);
        let (first_cpus, first_generation) = tree_affinity_generation(root.path(), 100).unwrap();
        let first = snapshot(root.path(), 100).unwrap();
        process(root.path(), 100, 1, &[(100, "1"), (101, "0")]);
        let (shifted_cpus, shifted_generation) =
            tree_affinity_generation(root.path(), 100).unwrap();
        let shifted = snapshot(root.path(), 100).unwrap();
        assert_ne!(first, shifted);
        assert_eq!(first_cpus, shifted_cpus);
        assert_ne!(first_generation, shifted_generation);
        let stat_file = root.path().join("100/task/101/stat");
        std::fs::write(stat_file, stat(101, 1, 200)).unwrap();
        let reused = snapshot(root.path(), 100).unwrap();
        assert_ne!(shifted, reused);
        assert_eq!(first.cpus(), reused.cpus());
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
                stat(pid, parent, u64::from(pid)),
            )
            .unwrap();
            std::fs::write(task.join("stat"), stat(pid, parent, u64::from(pid))).unwrap();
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
