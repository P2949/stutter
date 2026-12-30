use super::{restoration::Exits, *};
use crate::autotune::{
    active_config::{RollbackVerification, verify_rollback_restored_excluding},
    observation::{ActiveConfigSnapshot, AutotuneObservation},
};

/// Whether an acknowledged rollback left the action restored.
pub(super) enum Restoration {
    /// The read-back matches what was there before the apply.
    Verified(RollbackVerification),
    /// Every task the token names is gone: there is nothing left to restore.
    Exited,
    Unresolved(RollbackVerification),
}

/// A session that no longer scores a task has not shown that the task exited, so presence plays no part here.
pub(super) fn restoration(
    experiment: &LiveExperiment,
    post_rollback_active_config: Option<&ActiveConfigSnapshot>,
    observation: &AutotuneObservation,
    exits: &Exits,
) -> Restoration {
    if exits.all {
        return Restoration::Exited;
    }
    let verification =
        rollback_verification(experiment, post_rollback_active_config, observation, exits);
    if verification.verified {
        Restoration::Verified(verification)
    } else {
        Restoration::Unresolved(verification)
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
