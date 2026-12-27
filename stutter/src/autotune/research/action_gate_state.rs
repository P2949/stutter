use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
};

#[cfg(test)]
use super::super::action_child::ChildTarget;
use super::{KernelState, ProcessKernelState};

impl KernelState {
    /// Whether the only thing between this state and the original is masks someone else set: every
    /// differing thread holds neither its original mask nor the applied one. This says why a
    /// restoration is unproven; it never proves one.
    pub fn superseded_externally(&self, original: &KernelState, applied: &KernelState) -> bool {
        let mut without = self.clone();
        for (tid, now) in &mut without.tasks {
            if let (Some(before), Some(set)) = (original.tasks.get(tid), applied.tasks.get(tid))
                && now != set
            {
                now.clone_from(before);
            }
        }
        if without.cpus_allowed != applied.cpus_allowed {
            without.cpus_allowed.clone_from(&original.cpus_allowed);
        }
        !self.restored_to(original) && without.restored_to(original)
    }

    /// This state is the original one: the same cgroup and leader placement, the same process
    /// (start time and owner, when the original recorded them), and every thread the original saw
    /// that still exists back on its own CPUs. A thread that has since exited is not a difference;
    /// a newly observed thread is unprovable because no apply-time mask was recorded for it.
    pub fn restored_to(&self, original: &KernelState) -> bool {
        self.root_pid == original.root_pid
            && self.cgroup == original.cgroup
            && self.cpus_allowed == original.cpus_allowed
            && (original.identity.is_none() || self.identity == original.identity)
            && original
                .tasks
                .iter()
                .all(|(tid, cpus)| self.tasks.get(tid).is_none_or(|now| now == cpus))
            && self
                .tasks
                .keys()
                .all(|tid| original.tasks.contains_key(tid))
            && original.processes.iter().all(|(pid, state)| {
                self.processes.get(pid).is_none_or(|now| {
                    now.start_ticks == state.start_ticks
                        && now.uid == state.uid
                        && now.cgroup == state.cgroup
                        && (*pid == original.root_pid.unwrap_or_default()
                            || now.parent_pid == state.parent_pid)
                })
            })
            && self
                .processes
                .keys()
                .all(|pid| original.processes.contains_key(pid))
    }
}

/// Reads a process's kernel state independently of the worker (`None`: cannot say).
pub type StateProbe = Box<dyn Fn(u32, &[u32]) -> Option<KernelState> + Send>;

/// Reads the target tree plus any previously owned descendants that may have been reparented.
pub fn procfs_state_with_known_processes(pid: u32, known: &[u32]) -> Option<KernelState> {
    procfs_tree_state_at(Path::new("/proc"), pid, known)
}

pub(super) fn procfs_tree_state_at(
    proc_root: &Path,
    pid: u32,
    known: &[u32],
) -> Option<KernelState> {
    let before = process_inventory_at(proc_root)?;
    let root = *before.get(&pid)?;
    let tree = descendant_processes(pid, &before)?;
    let mut captured_processes = tree.clone();
    for known_pid in known {
        if before.contains_key(known_pid) {
            captured_processes.insert(*known_pid);
        }
    }
    let mut tasks = BTreeMap::new();
    let mut processes = BTreeMap::new();
    let mut root_cpus = None;
    let mut root_cgroup = None;
    for process_id in &captured_processes {
        let process_path = proc_root.join(process_id.to_string());
        let cpus = cpu_mask_from_status(&fs::read_to_string(process_path.join("status")).ok()?)?;
        let cgroup = fs::read_to_string(process_path.join("cgroup"))
            .ok()?
            .trim()
            .to_owned();
        let identity = before.get(process_id)?;
        processes.insert(
            *process_id,
            ProcessKernelState {
                parent_pid: identity.parent_pid,
                start_ticks: identity.start_ticks,
                uid: identity.uid,
                cgroup: cgroup.clone(),
            },
        );
        if *process_id == pid {
            root_cpus = Some(cpus);
            root_cgroup = Some(cgroup);
        }
        let listed = task_entries(
            fs::read_dir(process_path.join("task"))
                .ok()?
                .map(|entry| entry.map(|entry| (entry.file_name(), entry.path()))),
            MAX_TASKS,
        )?;
        for (tid, path) in listed {
            if tasks.len() >= MAX_TASKS {
                return None;
            }
            let mask = parse_tasks(std::iter::once((
                tid,
                fs::read_to_string(path.join("status")),
            )))?
            .remove(&tid)?;
            tasks.insert(tid, mask);
        }
    }

    // Recheck identity and membership after reading. A new descendant during capture makes the
    // snapshot incomplete; an existing descendant may exit and is then handled as a gone task.
    let after = process_inventory_at(proc_root)?;
    if after.get(&pid) != Some(&root) {
        return None;
    }
    let after_tree = descendant_processes(pid, &after)?;
    if after_tree
        .iter()
        .any(|process_id| !tree.contains(process_id))
    {
        return None;
    }
    for process_id in &captured_processes {
        if let Some(after_identity) = after.get(process_id)
            && before.get(process_id) != Some(after_identity)
        {
            return None;
        }
    }
    Some(KernelState {
        root_pid: Some(pid),
        cpus_allowed: root_cpus?,
        cgroup: root_cgroup?,
        tasks,
        processes,
        identity: Some((root.start_ticks, root.uid)),
    })
}

const MAX_TREE_PROCESSES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProcIdentity {
    pub(super) parent_pid: u32,
    pub(super) start_ticks: u64,
    pub(super) uid: u32,
}

pub(super) fn process_inventory_at(proc_root: &Path) -> Option<BTreeMap<u32, ProcIdentity>> {
    let mut inventory = BTreeMap::new();
    for entry in fs::read_dir(proc_root).ok()? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        let Some(process_id) = entry.file_name().to_str()?.parse::<u32>().ok() else {
            continue;
        };
        if inventory.len() >= MAX_TREE_PROCESSES {
            return None;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        let stat = match fs::read_to_string(entry.path().join("stat")) {
            Ok(stat) => stat,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        let fields = stat
            .rsplit_once(')')?
            .1
            .split_whitespace()
            .collect::<Vec<_>>();
        inventory.insert(
            process_id,
            ProcIdentity {
                parent_pid: fields.get(1)?.parse().ok()?,
                start_ticks: fields.get(19)?.parse().ok()?,
                uid: metadata.uid(),
            },
        );
    }
    Some(inventory)
}

pub(super) fn descendant_processes(
    root_pid: u32,
    inventory: &BTreeMap<u32, ProcIdentity>,
) -> Option<BTreeSet<u32>> {
    inventory.get(&root_pid)?;
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    for (process_id, identity) in inventory {
        children
            .entry(identity.parent_pid)
            .or_default()
            .push(*process_id);
    }
    let mut tree = BTreeSet::from([root_pid]);
    let mut pending = VecDeque::from([root_pid]);
    while let Some(parent) = pending.pop_front() {
        if let Some(descendants) = children.get(&parent) {
            for descendant in descendants {
                if tree.insert(*descendant) {
                    pending.push_back(*descendant);
                }
            }
        }
    }
    Some(tree)
}

pub(super) fn cpu_mask_from_status(status: &str) -> Option<String> {
    status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
        .map(|cpus| cpus.trim().to_owned())
}

/// Whether a read error says the thread no longer exists: its `/proc` entry is gone (`NotFound`) or the
/// kernel reports the task has exited while its file was being read (`ESRCH`). Either way it is an
/// exited thread, not an unreadable live one.
pub(super) fn thread_is_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// The most threads one process's state is read for; more is unknown, never a truncated answer.
pub(super) const MAX_TASKS: usize = 4096;

/// The threads of a process from its `task` directory listing, as (thread id, directory). An entry
/// that vanished while listing is gone; any other listing error, a name that is not a thread id, or
/// more than `max` entries makes the whole answer `None`.
pub(super) fn task_entries(
    entries: impl Iterator<Item = std::io::Result<(std::ffi::OsString, std::path::PathBuf)>>,
    max: usize,
) -> Option<Vec<(u32, std::path::PathBuf)>> {
    let mut listed = Vec::new();
    for entry in entries {
        let (name, path) = match entry {
            Ok(entry) => entry,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        if listed.len() >= max {
            return None;
        }
        listed.push((name.to_str()?.parse::<u32>().ok()?, path));
    }
    Some(listed)
}

/// The identity of a process observed to be the same before and after a capture, `None` when either
/// observation failed or they differ.
#[cfg(test)]
pub(super) fn steady_identity(
    before: Option<ChildTarget>,
    after: Option<ChildTarget>,
) -> Option<(u64, u32)> {
    let (before, after) = (before?, after?);
    (before == after).then_some((before.start_ticks, before.uid))
}

/// The allowed-CPU list of every thread from its status text. A thread whose status vanished (it
/// exited) is skipped; one that fails to read for any other reason makes the whole answer `None`:
/// an unreadable live thread must not look like an exited one.
pub(super) fn parse_tasks(
    items: impl Iterator<Item = (u32, std::io::Result<String>)>,
) -> Option<std::collections::BTreeMap<u32, String>> {
    let mut tasks = std::collections::BTreeMap::new();
    for (tid, text) in items {
        let text = match text {
            Ok(text) => text,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        let list = text
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
        tasks.insert(tid, list.trim().to_owned());
    }
    Some(tasks)
}
