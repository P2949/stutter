use super::{inherited::Inherited, restoration::Exits, *};
use crate::{
    actions::token::RollbackToken,
    autotune::{
        active_config::{
            RollbackVerification, verify_applied_affinity, verify_rollback_restored_excluding,
        },
        observation::{ActiveConfigSnapshot, ActiveTaskSnapshot, AutotuneObservation},
    },
};

/// `observation` with a task for every thread the token names that it does not hold, so that the read-back covers them,
/// and whether every live process of the token had its threads listed.
pub(super) fn with_token_tasks(
    observation: &AutotuneObservation,
    token: &RollbackToken,
) -> (AutotuneObservation, bool) {
    let mut all_listed = true;
    let mut observation = observation.clone();
    let mut tasks = super::restoration::token_tasks(token);
    // A thread made while the action held is in no token and may not be scored; its process's list has it.
    let processes: std::collections::BTreeSet<_> = tasks
        .iter()
        .filter_map(|(_, process_pid)| *process_pid)
        .collect();
    for process in processes {
        let gone = |error: &std::io::Error| {
            error.kind() == std::io::ErrorKind::NotFound
                || error.raw_os_error() == Some(libc::ESRCH)
        };
        let listed = match std::fs::read_dir(format!("/proc/{}/task", process.as_u32())) {
            Ok(listed) => listed,
            Err(error) => {
                all_listed &= gone(&error);
                continue;
            }
        };
        for entry in listed {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    all_listed &= gone(&error);
                    continue;
                }
            };
            if let Some(tid) = entry.file_name().to_str().and_then(|tid| tid.parse().ok()) {
                tasks.push((stutter_core::ids::Tid::new(tid), Some(process)));
            }
        }
    }
    for (tid, process_pid) in tasks {
        if observation.active_tasks.iter().all(|task| task.tid != tid) {
            observation.active_tasks.push(ActiveTaskSnapshot {
                tid,
                process_pid: process_pid.unwrap_or_else(|| tid.as_u32().into()),
                comm: String::new(),
                class: crate::process_tree::TaskClass::Unknown,
                process_starttime_ticks: None,
                task_starttime_ticks: None,
                cgroup_path: None,
            });
        }
    }
    (observation, all_listed)
}

/// A read-back that could not cover every thread verifies nothing.
pub(super) fn covering(restored: Restoration, all_listed: bool) -> Restoration {
    match restored {
        Restoration::Verified(_) | Restoration::Exited if !all_listed => {
            Restoration::Unresolved(RollbackVerification {
                verified: false,
                expected: "every thread of the target read back".to_owned(),
                actual: "a live process's threads could not be listed".to_owned(),
                reason_code: "rollback_threads_unlisted".to_owned(),
            })
        }
        other => other,
    }
}

/// Whether an acknowledged rollback left the action restored.
pub(super) enum Restoration {
    /// The read-back matches what was there before the apply.
    Verified(RollbackVerification),
    /// Every task the token names is gone: there is nothing left to restore.
    Exited,
    Unresolved(RollbackVerification),
}

/// What a thread born with the applied mask still shows, after every thread the token names is gone.
pub(super) fn still_inherited(
    token: &RollbackToken,
    baseline: Option<&ActiveConfigSnapshot>,
    post: Option<&ActiveConfigSnapshot>,
    exits: &Exits,
) -> Option<RollbackVerification> {
    if exits.nothing_left {
        return None;
    }
    // The process lives and what its other threads hold has to be read.
    let unproved = || {
        Some(RollbackVerification {
            verified: false,
            expected: "nothing left holding what was applied".to_owned(),
            actual: "not read".to_owned(),
            reason_code: "rollback_exit_unproved".to_owned(),
        })
    };
    let applied = match token {
        RollbackToken::CpuAffinityRestoreFile { applied, .. } => applied,
        other => {
            return match super::inherited::inherited(other) {
                Inherited::Nothing => None,
                Inherited::Held(tid) => Some(held(tid)),
                Inherited::Unknown => unproved(),
            };
        }
    };
    let (Some(baseline), Some(post)) = (baseline, post) else {
        return unproved();
    };
    Some(verify_applied_affinity(
        applied,
        baseline,
        post,
        &exits.exited,
    ))
    .filter(|verification| !verification.verified)
}

fn held(tid: u32) -> RollbackVerification {
    RollbackVerification {
        verified: false,
        expected: "no thread born while the change held still has it".to_owned(),
        actual: format!("tid={tid} has it"),
        reason_code: "rollback_state_mismatch".to_owned(),
    }
}

/// A session that no longer scores a task has not shown that the task exited, so presence plays no part here.
pub(super) fn restoration(
    experiment: &LiveExperiment,
    post_rollback_active_config: Option<&ActiveConfigSnapshot>,
    observation: &AutotuneObservation,
    exits: &Exits,
) -> Restoration {
    // Every changed thread can be gone while its process lives on in threads born with the applied mask.
    if exits.all {
        return still_inherited(
            &experiment.rollback,
            experiment.baseline_active_config.as_ref(),
            post_rollback_active_config,
            exits,
        )
        .map_or(Restoration::Exited, Restoration::Unresolved);
    }
    let verification = match (
        &experiment.rollback,
        experiment.baseline_active_config.as_ref(),
        post_rollback_active_config,
    ) {
        // The threads to read back are the ones the token says were changed, whether or not they are still scored.
        (RollbackToken::CpuAffinityRestoreFile { applied, .. }, Some(baseline), Some(post))
            if !applied.is_empty() =>
        {
            verify_applied_affinity(applied, baseline, post, &exits.exited)
        }
        _ => rollback_verification(experiment, post_rollback_active_config, observation, exits),
    };
    if !verification.verified {
        return Restoration::Unresolved(verification);
    }
    // The named threads are back; one born while the change held is in no record.
    match super::inherited::inherited(&experiment.rollback) {
        Inherited::Held(tid) => Restoration::Unresolved(held(tid)),
        _ => Restoration::Verified(verification),
    }
}

fn rollback_verification(
    experiment: &LiveExperiment,
    post_rollback_active_config: Option<&ActiveConfigSnapshot>,
    observation: &AutotuneObservation,
    exits: &Exits,
) -> RollbackVerification {
    let Some(baseline) = experiment.baseline_active_config.as_ref() else {
        return RollbackVerification {
            verified: false,
            expected: "apply-time active config baseline".to_owned(),
            actual: "missing".to_owned(),
            reason_code: "rollback_baseline_unavailable".to_owned(),
        };
    };
    match post_rollback_active_config {
        Some(post_rollback) => verify_rollback_restored_excluding(
            &experiment.candidate,
            baseline,
            post_rollback,
            &observation.active_tasks,
            &exits.exited,
        ),
        None => RollbackVerification {
            verified: false,
            expected: "post-rollback active config snapshot".to_owned(),
            actual: "missing".to_owned(),
            reason_code: "rollback_verification_unavailable".to_owned(),
        },
    }
}
pub(super) fn log_rollback_verification(
    experiment: &LiveExperiment,
    verification: &RollbackVerification,
) {
    if verification.verified {
        log::info!(
            "autotune_rollback_verification_passed experiment_id={} action_id={} expected={} actual={}",
            experiment.experiment_id.as_str(),
            experiment.action_id(),
            verification.expected,
            verification.actual
        );
    } else {
        log::error!(
            "autotune_rollback_verification_failed experiment_id={} action_id={} reason_code={} expected={} actual={}",
            experiment.experiment_id.as_str(),
            experiment.action_id(),
            verification.reason_code,
            verification.expected,
            verification.actual
        );
    }
}
