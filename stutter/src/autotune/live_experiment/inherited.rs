//! A priority, an I/O class, a uclamp bound or a cgroup placement is taken by threads born while it holds, which no
//! token names. CPU masks are verified against the apply-time snapshot instead.
use std::{
    io,
    path::{Path, PathBuf},
};

use crate::actions::{RollbackToken, TaskRestoreIdentity};

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Inherited {
    /// No thread the token does not name has what was applied.
    Nothing,
    Held(u32),
    /// The token does not say what was applied, or a thread could not be read.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Setting {
    Nice(i32),
    IoPrio(i32),
    Uclamp(u32, u32),
    Cgroup(PathBuf),
}

struct Named<'a> {
    identity: Option<&'a TaskRestoreIdentity>,
    tid: u32,
    original: Setting,
    applied: Option<Setting>,
    /// When the change was made, in clock ticks since boot.
    applied_at: Option<u64>,
}

fn named(token: &RollbackToken) -> Option<Vec<Named<'_>>> {
    Some(match token {
        RollbackToken::NiceRestore { records } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::Nice(r.original_nice),
                applied: r.applied_nice.map(Setting::Nice),
                applied_at: r.applied_at_ticks,
            })
            .collect(),
        RollbackToken::IoPrioRestore { records } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::IoPrio(r.original_ioprio),
                applied: r.applied_ioprio.map(Setting::IoPrio),
                applied_at: r.applied_at_ticks,
            })
            .collect(),
        RollbackToken::UclampRestore { records } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::Uclamp(r.original_util_min, r.original_util_max),
                applied: r.applied_util.map(|(min, max)| Setting::Uclamp(min, max)),
                applied_at: r.applied_at_ticks,
            })
            .collect(),
        RollbackToken::CgroupRestore { records, .. } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::Cgroup(r.original_cgroup.clone()),
                applied: r.applied_cgroup.clone().map(Setting::Cgroup),
                applied_at: r.applied_at_ticks,
            })
            .collect(),
        _ => return None,
    })
}

fn gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// A command name may be cut inside a character, so the line is not held to be UTF-8.
fn stat_line(dir: &Path) -> io::Result<String> {
    let bytes = std::fs::read(dir.join("stat"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn start_ticks(dir: &Path) -> io::Result<Option<u64>> {
    Ok(crate::process::snapshot::parse_proc_stat_starttime(
        &stat_line(dir)?,
    ))
}

/// A task that has ended and only waits to be reaped runs with nothing, whatever it still reports.
fn ended(stat: &str) -> bool {
    stat.rsplit_once(')')
        .is_some_and(|(_, rest)| matches!(rest.split_whitespace().next(), Some("Z" | "X")))
}

/// What a thread has now, of the same kind as `like`. `None` when it cannot be read.
fn read_setting(dir: &Path, tid: u32, like: &Setting) -> Option<Setting> {
    match like {
        Setting::Nice(_) => crate::actions::nice::read_current_nice(tid)
            .ok()
            .map(Setting::Nice),
        Setting::IoPrio(_) => crate::actions::ioprio::read_task_ioprio(tid)
            .ok()
            .map(Setting::IoPrio),
        Setting::Uclamp(..) => crate::actions::uclamp::read_current_uclamp(tid)
            .ok()
            .map(|(min, max)| Setting::Uclamp(min, max)),
        Setting::Cgroup(_) => std::fs::read_to_string(dir.join("cgroup"))
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("0::"))
            .map(|path| Setting::Cgroup(PathBuf::from(path))),
    }
}

pub(crate) fn inherited(token: &RollbackToken) -> Inherited {
    inherited_with(Path::new("/proc"), token, read_setting)
}

/// The parent and start time in a `stat` line. The command name before them may hold anything.
fn parent_and_start(stat: &str) -> Option<(u32, u64)> {
    let parent = stat.rsplit_once(')')?.1.split_whitespace().nth(1)?;
    Some((
        parent.parse().ok()?,
        crate::process::snapshot::parse_proc_stat_starttime(stat)?,
    ))
}

/// Processes born under the change that descend from a changed one through processes also born under it.
fn children_born_after(
    proc_root: &Path,
    parents: &[(u32, u64)],
    born_under: u64,
    unread: &mut bool,
) -> Vec<u32> {
    if parents.is_empty() {
        return Vec::new();
    }
    let Ok(listed) = std::fs::read_dir(proc_root) else {
        *unread = true;
        return Vec::new();
    };
    let born: Vec<(u32, u32)> = listed
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<u32>().ok())
        .filter_map(|pid| {
            // A leader that has ended may still have threads and children, so it is kept here.
            let stat = stat_line(&proc_root.join(pid.to_string()))
                .inspect_err(|error| *unread |= !gone(error))
                .ok()?;
            let (parent, started) = parent_and_start(&stat)?;
            (started >= born_under).then_some((pid, parent))
        })
        .collect();
    let mut known: std::collections::BTreeSet<u32> = parents.iter().map(|(pid, _)| *pid).collect();
    let mut found = Vec::new();
    loop {
        let next: Vec<u32> = born
            .iter()
            .filter(|(pid, parent)| known.contains(parent) && !known.contains(pid))
            .map(|(pid, _)| *pid)
            .collect();
        if next.is_empty() {
            return found;
        }
        known.extend(&next);
        found.extend(next);
    }
}

/// Whether nothing still holds what a token applied: nothing of the changed processes is left, or, for a kind that
/// can be looked for, every named thread is gone and no other one has it.
pub(crate) fn nothing_holds(token: &RollbackToken, exits: &super::restoration::Exits) -> bool {
    exits.nothing_left
        || (exits.all && named(token).is_some() && inherited(token) == Inherited::Nothing)
}

/// For recovery: a restore that left the change in a thread born under it has not restored it. A token that does not
/// say what was applied is not refused here.
pub(crate) fn none_held(token: &RollbackToken) -> anyhow::Result<()> {
    if let Inherited::Held(tid) = inherited(token) {
        anyhow::bail!(
            "thread {tid} was born while the change held and still has it; restore it by hand"
        );
    }
    Ok(())
}

pub(crate) fn inherited_with(
    proc_root: &Path,
    token: &RollbackToken,
    read: impl Fn(&Path, u32, &Setting) -> Option<Setting>,
) -> Inherited {
    let Some(named) = named(token) else {
        return Inherited::Nothing;
    };
    if named.is_empty() {
        return Inherited::Unknown;
    }
    let mut processes = std::collections::BTreeSet::new();
    let mut applied = Vec::new();
    let mut newest_named = 0;
    // The earliest of the records' apply times; `None` when any record lacks one.
    let mut applied_at = Some(u64::MAX);
    for task in &named {
        applied_at = applied_at
            .zip(task.applied_at)
            .map(|(earliest, at)| earliest.min(at));
        let Some(identity) = task.identity else {
            return Inherited::Unknown;
        };
        let (Some(pid), Some(setting)) = (identity.process_pid, task.applied.as_ref()) else {
            return Inherited::Unknown;
        };
        processes.insert((pid.as_u32(), identity.process_starttime_ticks));
        newest_named = newest_named.max(identity.starttime_ticks.unwrap_or(0));
        // A value some thread had before the apply shows nothing about where a thread got it.
        if !named.iter().any(|other| other.original == *setting) && !applied.contains(setting) {
            applied.push(setting.clone());
        }
    }
    let Some(like) = applied.first().cloned() else {
        return Inherited::Nothing;
    };
    // A value passes to a thread or a child as it is born, so only one born under the change can have taken it. A
    // record that does not say when that was leaves only the age of the threads it names to go by.
    let born_under = applied_at.unwrap_or(newest_named);
    let mut unread = false;
    let mut live = Vec::new();
    for (pid, started) in processes {
        match start_ticks(&proc_root.join(pid.to_string())) {
            // The id names another process now, and the one that was changed is gone.
            Ok(now) if started.zip(now).is_some_and(|(then, now)| then != now) => {}
            // Moving one thread into a cgroup moves its whole process, so there every thread of it counts.
            Ok(_) => live.push((
                pid,
                if matches!(like, Setting::Cgroup(_)) {
                    0
                } else {
                    born_under
                },
            )),
            Err(error) => unread |= !gone(&error),
        }
    }
    let children = children_born_after(proc_root, &live, born_under, &mut unread);
    live.extend(children.into_iter().map(|pid| (pid, born_under)));
    for (pid, born_after) in live {
        let tasks = match std::fs::read_dir(proc_root.join(pid.to_string()).join("task")) {
            Ok(tasks) => tasks,
            Err(error) => {
                unread |= !gone(&error);
                continue;
            }
        };
        for entry in tasks {
            let Ok(entry) = entry else {
                unread = true;
                continue;
            };
            let Some(tid) = entry
                .file_name()
                .to_str()
                .and_then(|tid| tid.parse::<u32>().ok())
            else {
                continue;
            };
            if named.iter().any(|task| task.tid == tid) {
                continue;
            }
            let dir = entry.path();
            match stat_line(&dir) {
                Ok(stat)
                    if ended(&stat)
                        || crate::process::snapshot::parse_proc_stat_starttime(&stat)
                            .is_some_and(|born| born < born_after) =>
                {
                    continue;
                }
                Ok(_) => {}
                Err(error) => {
                    unread |= !gone(&error);
                    continue;
                }
            }
            match read(&dir, tid, &like) {
                Some(now) if applied.contains(&now) => return Inherited::Held(tid),
                Some(_) => {}
                None => unread |= dir.join("stat").exists(),
            }
        }
    }
    if unread {
        Inherited::Unknown
    } else {
        Inherited::Nothing
    }
}

#[cfg(test)]
#[path = "inherited_tests.rs"]
mod tests;
