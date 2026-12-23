//! Live target identity revalidation before privileged apply execution.

use std::{fmt, path::Path};

use crate::{
    actions::{
        TaskIdentity,
        precommit::{AbortReason, AbortedBeforeMutation},
    },
    autotune::planning::candidate::CandidateAction,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TargetRevalidationError {
    MissingTid {
        tid: u32,
    },
    StarttimeMismatch {
        tid: u32,
        expected: u64,
        actual: Option<u64>,
    },
    ProcessPidMismatch {
        tid: u32,
        expected: u32,
        actual: Option<u32>,
    },
    CommMismatch {
        tid: u32,
        expected: String,
        actual: Option<String>,
    },
    /// The task belongs to something the desktop session depends on.
    SessionCritical {
        tid: u32,
        class: crate::process_tree::TaskClass,
    },
    /// The task's state could not be established; this is not evidence that it is gone.
    Unreadable {
        tid: u32,
        detail: String,
    },
}

impl TargetRevalidationError {
    pub fn reason_code(&self) -> &'static str {
        match self {
            Self::MissingTid { .. } => "target_revalidation_missing_tid",
            Self::StarttimeMismatch { .. } => "target_revalidation_starttime_mismatch",
            Self::ProcessPidMismatch { .. } => "target_revalidation_process_pid_mismatch",
            Self::CommMismatch { .. } => "target_revalidation_comm_mismatch",
            Self::Unreadable { .. } => "target_revalidation_unreadable",
            Self::SessionCritical { .. } => "target_revalidation_session_critical",
        }
    }
}

impl fmt::Display for TargetRevalidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingTid { tid } => {
                write!(f, "{}: tid={tid} is missing", self.reason_code())
            }
            Self::StarttimeMismatch {
                tid,
                expected,
                actual,
            } => write!(
                f,
                "{}: tid={tid} expected_starttime={expected} actual_starttime={actual:?}",
                self.reason_code()
            ),
            Self::ProcessPidMismatch {
                tid,
                expected,
                actual,
            } => write!(
                f,
                "{}: tid={tid} expected_process_pid={expected} actual_process_pid={actual:?}",
                self.reason_code()
            ),
            Self::CommMismatch {
                tid,
                expected,
                actual,
            } => write!(
                f,
                "{}: tid={tid} expected_comm={expected:?} actual_comm={actual:?}",
                self.reason_code()
            ),
            Self::SessionCritical { tid, class } => write!(
                f,
                "{}: tid={tid} is {class:?} and is never changed",
                self.reason_code()
            ),
            Self::Unreadable { tid, detail } => {
                write!(f, "{}: tid={tid} {detail}", self.reason_code())
            }
        }
    }
}

impl std::error::Error for TargetRevalidationError {}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LiveTaskIdentity {
    tid: u32,
    process_pid: Option<u32>,
    comm: Option<String>,
    starttime_ticks: Option<u64>,
}

pub(crate) fn revalidate_candidate_targets(
    candidate: &CandidateAction,
    proc_root: &Path,
) -> anyhow::Result<()> {
    for target in candidate_task_identities(candidate) {
        revalidate_task_identity(&target, proc_root).map_err(|err| {
            // Identity checks run before the first write: a vanished or replaced task is a stale
            // candidate, never a fault.
            let reason = match err {
                TargetRevalidationError::MissingTid { .. } => AbortReason::TargetGone,
                TargetRevalidationError::Unreadable { .. } => {
                    return anyhow::Error::new(err);
                }
                _ => AbortReason::TargetReplaced,
            };
            anyhow::Error::new(AbortedBeforeMutation::new(reason, err.to_string()))
        })?;
    }

    refuse_session_critical_targets(candidate, proc_root)?;

    Ok(())
}

/// Per-task actions only: a profile or placement names its tree root, which may well be the
/// compositor that launched the game being tuned.
fn refuse_session_critical_targets(
    candidate: &CandidateAction,
    proc_root: &Path,
) -> anyhow::Result<()> {
    let targets = match candidate {
        CandidateAction::Nice { plan } => plan.action.targets.clone(),
        CandidateAction::IoPrio { plan } => plan.action.targets.clone(),
        CandidateAction::Uclamp { plan } => plan.action.targets.clone(),
        CandidateAction::CgroupPlacement { plan } => plan
            .action
            .targets
            .iter()
            .map(|target| target.identity.clone())
            .collect(),
        _ => Vec::new(),
    };
    for target in targets {
        let tid = target.tid.as_u32();
        let process_pid = target.process_pid.map_or(tid, |pid| pid.as_u32());
        let comm = target.comm.as_deref().unwrap_or_default();
        if let Some(class) =
            crate::autotune::protection::live_session_critical_class(proc_root, process_pid, comm)
        {
            return Err(TargetRevalidationError::SessionCritical { tid, class }.into());
        }
    }
    Ok(())
}

fn revalidate_task_identity(
    target: &TaskIdentity,
    proc_root: &Path,
) -> Result<(), TargetRevalidationError> {
    let live = read_live_task_identity(proc_root, target).map_err(|failure| match failure {
        LiveReadFailure::Gone => TargetRevalidationError::MissingTid {
            tid: target.tid.as_u32(),
        },
        LiveReadFailure::Unknown(detail) => TargetRevalidationError::Unreadable {
            tid: target.tid.as_u32(),
            detail,
        },
    })?;

    if let Some(expected_pid) = target.process_pid
        && live.process_pid != Some(expected_pid.as_u32())
    {
        return Err(TargetRevalidationError::ProcessPidMismatch {
            tid: target.tid.as_u32(),
            expected: expected_pid.as_u32(),
            actual: live.process_pid,
        });
    }

    if let Some(expected_starttime) = target.starttime_ticks
        && live.starttime_ticks != Some(expected_starttime)
    {
        return Err(TargetRevalidationError::StarttimeMismatch {
            tid: target.tid.as_u32(),
            expected: expected_starttime,
            actual: live.starttime_ticks,
        });
    }

    if let Some(expected_comm) = target.comm.as_deref()
        && live.comm.as_deref() != Some(expected_comm)
    {
        return Err(TargetRevalidationError::CommMismatch {
            tid: target.tid.as_u32(),
            expected: expected_comm.to_owned(),
            actual: live.comm,
        });
    }

    Ok(())
}

pub(super) fn candidate_task_identities(candidate: &CandidateAction) -> Vec<TaskIdentity> {
    match candidate {
        CandidateAction::Nice { plan } => plan.action.targets.clone(),
        CandidateAction::IoPrio { plan } => plan.action.targets.clone(),
        CandidateAction::Uclamp { plan } => plan.action.targets.clone(),
        CandidateAction::CgroupPlacement { plan } => {
            let mut targets: Vec<_> = plan
                .action
                .targets
                .iter()
                .map(|target| target.identity.clone())
                .collect();
            if let (Some(pid), Some(ticks)) =
                (plan.target_root_pid, plan.target_root_starttime_ticks)
            {
                targets.push(TaskIdentity {
                    tid: pid.into(),
                    process_pid: Some(pid.into()),
                    comm: None,
                    starttime_ticks: Some(ticks),
                });
            }
            targets
        }
        CandidateAction::CpuAffinityProfile { plan } => vec![TaskIdentity {
            tid: (plan.tree_pid).into(),
            process_pid: Some((plan.tree_pid).into()),
            comm: None,
            starttime_ticks: plan.tree_starttime_ticks,
        }],
        _ => Vec::new(),
    }
}

/// Why a task's identity could not be read. Only a missing entry proves the task is gone; any
/// other failure means its state is unknown, and unknown never takes the stale-candidate path.
#[derive(Debug)]
enum LiveReadFailure {
    Gone,
    Unknown(String),
}

fn read_live_task_identity(
    proc_root: &Path,
    target: &TaskIdentity,
) -> Result<LiveTaskIdentity, LiveReadFailure> {
    if let Some(process_pid) = target.process_pid {
        let task_stat = proc_root
            .join(process_pid.to_string())
            .join("task")
            .join(target.tid.to_string())
            .join("stat");
        match read_identity_from_stat(&task_stat, target.tid.as_u32(), Some(process_pid.as_u32())) {
            Ok(identity) => return Ok(identity),
            Err(LiveReadFailure::Gone) => {}
            Err(unknown) => return Err(unknown),
        }
    }
    read_top_level_task_identity(proc_root, target.tid.as_u32())
}

fn read_top_level_task_identity(
    proc_root: &Path,
    tid: u32,
) -> Result<LiveTaskIdentity, LiveReadFailure> {
    let stat_path = proc_root.join(tid.to_string()).join("stat");
    let mut identity = read_identity_from_stat(&stat_path, tid, None)?;
    identity.process_pid = Some(read_tgid_from_status(
        &proc_root.join(tid.to_string()).join("status"),
    )?);
    Ok(identity)
}

fn read_identity_from_stat(
    path: &Path,
    expected_tid: u32,
    process_pid: Option<u32>,
) -> Result<LiveTaskIdentity, LiveReadFailure> {
    let stat = match std::fs::read_to_string(path) {
        Ok(stat) => stat,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(LiveReadFailure::Gone);
        }
        Err(error) => {
            return Err(LiveReadFailure::Unknown(format!(
                "{}: {error}",
                path.display()
            )));
        }
    };
    let unknown = |what: &str| LiveReadFailure::Unknown(format!("{}: {what}", path.display()));
    let (stat_tid, comm) =
        parse_proc_stat_tid_and_comm(&stat).ok_or_else(|| unknown("malformed stat"))?;
    if stat_tid != expected_tid {
        return Err(unknown("stat names a different task"));
    }

    Ok(LiveTaskIdentity {
        tid: expected_tid,
        process_pid,
        comm: Some(comm),
        starttime_ticks: crate::process_tree::parse_proc_stat_starttime(&stat),
    })
}

fn parse_proc_stat_tid_and_comm(stat: &str) -> Option<(u32, String)> {
    let open = stat.find('(')?;
    let close = stat.rfind(") ")?;
    let tid = stat[..open].trim().parse().ok()?;
    Some((tid, stat[open + 1..close].to_owned()))
}

/// The task's process id. A task that is gone is `Gone`; a status that cannot be read or does not
/// name a process is `Unknown`, never mistaken for a different process.
fn read_tgid_from_status(path: &Path) -> Result<u32, LiveReadFailure> {
    let status = match std::fs::read_to_string(path) {
        Ok(status) => status,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(LiveReadFailure::Gone);
        }
        Err(error) => {
            return Err(LiveReadFailure::Unknown(format!(
                "{}: {error}",
                path.display()
            )));
        }
    };
    status
        .lines()
        .find_map(|line| line.strip_prefix("Tgid:")?.trim().parse().ok())
        .ok_or_else(|| LiveReadFailure::Unknown(format!("{}: malformed status", path.display())))
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn the_process_id_comes_from_the_tgid_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status");
        std::fs::write(&path, "Name:\tgame\nTgid:\t4242\nPid:\t4243\n").unwrap();
        assert_eq!(read_tgid_from_status(&path).unwrap(), 4242);
    }

    #[test]
    fn a_missing_status_is_a_gone_task_and_a_malformed_one_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("status");
        assert!(matches!(
            read_tgid_from_status(&path),
            Err(LiveReadFailure::Gone)
        ));
        std::fs::write(&path, "Name:\tgame\n").unwrap();
        assert!(matches!(
            read_tgid_from_status(&path),
            Err(LiveReadFailure::Unknown(_))
        ));
        // A directory cannot be read as a file: an I/O failure, not a different process.
        let unreadable = dir.path().join("dir");
        std::fs::create_dir(&unreadable).unwrap();
        assert!(matches!(
            read_tgid_from_status(&unreadable),
            Err(LiveReadFailure::Unknown(_))
        ));
    }
}
