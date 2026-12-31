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
            })
            .collect(),
        RollbackToken::IoPrioRestore { records } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::IoPrio(r.original_ioprio),
                applied: r.applied_ioprio.map(Setting::IoPrio),
            })
            .collect(),
        RollbackToken::UclampRestore { records } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::Uclamp(r.original_util_min, r.original_util_max),
                applied: r.applied_util.map(|(min, max)| Setting::Uclamp(min, max)),
            })
            .collect(),
        RollbackToken::CgroupRestore { records, .. } => records
            .iter()
            .map(|r| Named {
                identity: r.identity.as_ref(),
                tid: r.tid(),
                original: Setting::Cgroup(r.original_cgroup.clone()),
                applied: r.applied_cgroup.clone().map(Setting::Cgroup),
            })
            .collect(),
        _ => return None,
    })
}

fn gone(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

fn start_ticks(dir: &Path) -> io::Result<Option<u64>> {
    let stat = std::fs::read_to_string(dir.join("stat"))?;
    Ok(crate::process::snapshot::parse_proc_stat_starttime(&stat))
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
    for task in &named {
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
    // Priorities pass to threads as they are born, so only a thread no older than the named ones can have taken one.
    // Moving one thread into a cgroup moves its whole process, so there every thread counts.
    let born_after = if matches!(like, Setting::Cgroup(_)) {
        0
    } else {
        newest_named
    };
    let mut unread = false;
    for (pid, started) in processes {
        let process = proc_root.join(pid.to_string());
        match start_ticks(&process) {
            // The id names another process now, and the one that was changed is gone.
            Ok(now) if started.zip(now).is_some_and(|(then, now)| then != now) => continue,
            Ok(_) => {}
            Err(error) => {
                unread |= !gone(&error);
                continue;
            }
        }
        let tasks = match std::fs::read_dir(process.join("task")) {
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
            match start_ticks(&dir) {
                Ok(Some(born)) if born < born_after => continue,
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
