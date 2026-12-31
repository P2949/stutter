//! What a rollback's answer proves. An executor that returns without an error has acknowledged the request; the action
//! counts as restored only when the values read back match the ones from before the apply, or when every task the token
//! names is proved to be gone. Anything else is unresolved: it is kept, recorded and, where the token is single-use,
//! never sent again.

use std::{collections::BTreeSet, path::Path};

use crate::actions::{
    model::TaskRestoreIdentity,
    restore_identity::{RestoreIdentityStatus, verify_task_identity},
    token::RollbackToken,
};

/// The tasks of a token that are proved gone.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Exits {
    pub(crate) exited: BTreeSet<u32>,
    /// Every task the token names is gone, and it names at least one.
    pub(crate) all: bool,
    /// Nothing can still hold what was applied. Priorities and CPU masks are inherited by new threads, and a cgroup
    /// move takes the whole process, so the named threads being gone is not enough while their process lives.
    pub(crate) nothing_left: bool,
}

/// Only a task that is not there, or whose id now names a task started at another time, has exited.
fn exited(proc_root: &Path, identity: &TaskRestoreIdentity) -> bool {
    match verify_task_identity(proc_root, identity) {
        RestoreIdentityStatus::Missing => true,
        RestoreIdentityStatus::Mismatch { reason } => {
            reason.starts_with("starttime_ticks mismatch")
        }
        RestoreIdentityStatus::SameTask | RestoreIdentityStatus::UnknownLegacy => false,
    }
}

fn start_ticks(proc_root: &Path, id: u32) -> std::io::Result<Option<u64>> {
    let stat = std::fs::read_to_string(proc_root.join(id.to_string()).join("stat"))?;
    Ok(crate::process::snapshot::parse_proc_stat_starttime(&stat))
}

fn gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// The threads a token names, with the process each belonged to where the token says.
pub(crate) fn token_tasks(
    token: &RollbackToken,
) -> Vec<(stutter_core::ids::Tid, Option<stutter_core::ids::Pid>)> {
    let of = |tid, identity: &Option<TaskRestoreIdentity>| {
        (
            tid,
            identity.as_ref().and_then(|identity| identity.process_pid),
        )
    };
    match token {
        RollbackToken::NiceRestore { records } => {
            records.iter().map(|r| of(r.tid, &r.identity)).collect()
        }
        RollbackToken::IoPrioRestore { records } => {
            records.iter().map(|r| of(r.tid, &r.identity)).collect()
        }
        RollbackToken::UclampRestore { records } => {
            records.iter().map(|r| of(r.tid, &r.identity)).collect()
        }
        RollbackToken::CgroupRestore { records, .. } => {
            records.iter().map(|r| of(r.tid, &r.identity)).collect()
        }
        RollbackToken::CpuAffinityRestoreFile { applied, .. } => {
            applied.iter().map(|a| (a.tid, a.process_pid)).collect()
        }
        _ => Vec::new(),
    }
}

/// Which of the token's tasks are proved gone. A token of a host-wide setting names no task and is never "gone".
pub(crate) fn token_exits(proc_root: &Path, token: &RollbackToken) -> Exits {
    // One entry per task the token names: its id and whether it is proved gone.
    let mut tasks: Vec<(u32, bool)> = Vec::new();
    let mut process_lives = false;
    let mut identified = |tid: u32, identity: Option<&TaskRestoreIdentity>| {
        let gone_thread = identity.is_some_and(|identity| exited(proc_root, identity));
        // Where the token names no process, the thread is all there is to go by.
        let process_gone = identity
            .and_then(|identity| Some((identity.process_pid?, identity.process_starttime_ticks)))
            .map_or(gone_thread, |(pid, then)| {
                match start_ticks(proc_root, pid.as_u32()) {
                    Ok(Some(now)) => then.is_some_and(|then| now != then),
                    Ok(None) => false,
                    Err(error) => gone(&error),
                }
            });
        process_lives |= !process_gone;
        tasks.push((tid, gone_thread));
    };
    match token {
        RollbackToken::NiceRestore { records } => records
            .iter()
            .for_each(|r| identified(r.tid.as_u32(), r.identity.as_ref())),
        RollbackToken::IoPrioRestore { records } => records
            .iter()
            .for_each(|r| identified(r.tid.as_u32(), r.identity.as_ref())),
        RollbackToken::UclampRestore { records } => records
            .iter()
            .for_each(|r| identified(r.tid.as_u32(), r.identity.as_ref())),
        RollbackToken::CgroupRestore { records, .. } => records
            .iter()
            .for_each(|r| identified(r.tid.as_u32(), r.identity.as_ref())),
        RollbackToken::CpuAffinityRestoreFile { applied, .. } => {
            for task in applied {
                let tid = task.tid.as_u32();
                // The thread is gone when its id is, or names a thread that started at another time; its process when
                // that id names another start or none.
                let thread = match start_ticks(proc_root, tid) {
                    Ok(now) => task
                        .task_starttime_ticks
                        .zip(now)
                        .is_some_and(|(then, now)| now != then),
                    Err(error) => gone(&error),
                };
                let process = task
                    .process_pid
                    .zip(task.process_starttime_ticks)
                    .is_some_and(|(pid, then)| match start_ticks(proc_root, pid.as_u32()) {
                        Ok(Some(now)) => now != then,
                        Ok(None) => false,
                        Err(error) => gone(&error),
                    });
                process_lives |= !process;
                tasks.push((tid, thread || process));
            }
        }
        _ => {}
    }
    let all = !tasks.is_empty() && tasks.iter().all(|(_, gone)| *gone);
    Exits {
        all,
        nothing_left: all && !process_lives,
        exited: tasks
            .into_iter()
            .filter_map(|(tid, gone)| gone.then_some(tid))
            .collect(),
    }
}

#[cfg(test)]
#[path = "restoration_tests.rs"]
mod tests;
