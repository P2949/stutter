use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use crate::{
    autotune::observation::{
        ActiveTaskSnapshot, ProtectedTask, is_protected_task_class, protected_task_reason,
    },
    process_tree::{TaskClass, TaskMap},
};

/// Resolve the selected process tree from the target snapshot. A focus group
/// supplies membership only when no explicit root selection takes precedence.
pub(crate) fn runnable_target_processes(
    root_pid: Option<u32>,
    explicit_root: bool,
    focus: Option<&super::AutotuneObservationFocus>,
    active_tasks: &TaskMap,
) -> BTreeSet<u32> {
    let Some(root_pid) = root_pid.filter(|pid| *pid > 0) else {
        return BTreeSet::new();
    };
    if !active_tasks
        .values()
        .any(|task| task.process_id().as_u32() == root_pid)
    {
        return BTreeSet::new();
    }
    let mut members = BTreeSet::from([root_pid]);
    if !explicit_root && let Some(focus) = focus {
        members.extend(focus.member_pids.iter().copied().filter(|pid| *pid > 0));
    }
    loop {
        let before = members.len();
        for task in active_tasks.values() {
            if members.contains(&task.parent_process_id().as_u32()) {
                members.insert(task.process_id().as_u32());
            }
        }
        if members.len() == before {
            break;
        }
    }
    members
}

/// The exact (pid, start time) identity of every member of the selected process tree whose start time is known; a member
/// with no known start time has no identity and no record can be shown to be its own.
pub(crate) fn runnable_target_identities(
    members: &BTreeSet<u32>,
    active_tasks: &TaskMap,
) -> std::collections::BTreeMap<u32, u64> {
    active_tasks
        .values()
        .filter(|task| members.contains(&task.process_id().as_u32()))
        .filter_map(|task| Some((task.process_id().as_u32(), task.process_starttime_ticks?)))
        .collect()
}

pub(crate) fn protected_tasks_from_active_tasks(active_tasks: &TaskMap) -> Vec<ProtectedTask> {
    let mut processes = BTreeMap::new();
    let mut protected = BTreeMap::new();
    for task in active_tasks.values() {
        let pid = task.process_id().as_u32();
        let executable = task.exe_dev.zip(task.exe_ino);
        processes.insert(pid, (task.parent_process_id().as_u32(), executable));
        if is_protected_task_class(task.class) {
            protected.insert(pid, task.class);
        }
    }
    active_tasks
        .values()
        .filter_map(|task| {
            let pid = task.process_id().as_u32();
            let reason = if is_protected_task_class(task.class) {
                protected_task_reason(task.class).to_owned()
            } else if let Some(class) = protected.get(&pid) {
                format!(
                    "thread of a protected process: {}",
                    protected_task_reason(*class)
                )
            } else {
                let class = helper_of(pid, &processes, &protected)?;
                format!(
                    "helper of a protected process: {}",
                    protected_task_reason(class)
                )
            };
            Some(ProtectedTask {
                tid: task.task_id(),
                process_pid: task.process_id(),
                comm: task.comm.clone(),
                class: task.class,
                reason,
            })
        })
        .collect()
}

/// A process's parent and the (device, inode) of its executable.
type Lineage = (u32, Option<(u64, u64)>);

/// A descendant running the same executable as a protected ancestor is part of that program. An
/// application a compositor launched runs another one and is not.
fn helper_of(
    pid: u32,
    processes: &BTreeMap<u32, Lineage>,
    protected: &BTreeMap<u32, TaskClass>,
) -> Option<TaskClass> {
    let (mut parent, executable) = *processes.get(&pid)?;
    let executable = executable?;
    for _ in 0..64 {
        let (grandparent, parent_executable) = *processes.get(&parent)?;
        if parent_executable != Some(executable) {
            return None;
        }
        if let Some(class) = protected.get(&parent) {
            return Some(*class);
        }
        parent = grandparent;
    }
    None
}

pub(crate) fn active_task_snapshots_from_active_tasks(
    proc_root: &Path,
    active_tasks: &TaskMap,
) -> Vec<ActiveTaskSnapshot> {
    active_tasks
        .values()
        .map(|task| ActiveTaskSnapshot {
            tid: task.task_id(),
            process_pid: task.process_id(),
            comm: task.comm.clone(),
            class: task.class,
            process_starttime_ticks: task.process_starttime_ticks,
            task_starttime_ticks: task.task_starttime_ticks,
            cgroup_path: read_proc_cgroup_path(proc_root, task.task_id().as_u32()),
        })
        .collect()
}
pub(crate) fn read_proc_cgroup_path(proc_root: &Path, pid: u32) -> Option<String> {
    let text = fs::read_to_string(proc_root.join(pid.to_string()).join("cgroup")).ok()?;
    crate::process::procfs::cgroup_path_of(&text).map(str::to_owned)
}
