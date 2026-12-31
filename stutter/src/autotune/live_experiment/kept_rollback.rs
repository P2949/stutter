//! Durable bookkeeping for kept actions: each is written to the kept-action ledger before it counts
//! as kept, and released (rolled back, then retired) when the workload or the controller ends.
use super::{
    journal::{controller_journal_path, write_controller_journal_phase_for_live_experiment},
    rollback::{Restoration, covering, restoration, with_token_tasks},
    *,
};
use crate::{
    audit::{AuditEvent, append_audit_event_to_path},
    autotune::{
        controller_journal::{
            ControllerJournalState, read_controller_journal, write_controller_journal_clean,
        },
        kept::ActiveProfileState,
        kept_ledger::{KeptLedgerEntry, kept_ledger_path, record_kept, retire_kept},
        objective::ObjectiveSignals,
        observation::AutotuneObservation,
    },
};

/// Whether the experiment's token was issued by the privileged worker, which answers it once.
/// An affinity token whose restore file is gone has nothing left to send: only its read-back can be repeated.
pub(super) fn restore_file_gone(token: &crate::actions::RollbackToken) -> bool {
    matches!(
        token,
        crate::actions::RollbackToken::CpuAffinityRestoreFile { path, .. } if !path.exists()
    )
}

pub(super) fn worker_managed(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
) -> bool {
    !input.simulate_action_effects
        && (input.worker_only_mutation
            || (input.mode == crate::daemon::policy::DaemonMode::ApplyMediumRisk
                && experiment.safety_class > crate::actions::SafetyClass::ReversibleLowRisk))
}

/// What a release did. A failed action stays kept, in memory and in the ledger.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct KeptRelease {
    pub(crate) restored: usize,
    pub(crate) failed: usize,
}

impl LiveExperimentManager {
    /// Make a keep durable: the ledger entry first, then the journal's Keeping phase. The journal
    /// only ever names the experiment in flight, so the ledger is what keeps an earlier kept
    /// action recoverable once the next experiment starts. A failure leaves nothing half-kept.
    pub(super) fn commit_keep_durably(
        input: &LiveExperimentManagerInput<'_>,
        experiment: &LiveExperiment,
        observation: &AutotuneObservation,
    ) -> anyhow::Result<()> {
        Self::record_kept_durably(input, experiment, observation.now_unix_nanos, false)?;
        write_controller_journal_phase_for_live_experiment(
            input,
            experiment,
            observation,
            ControllerJournalState::Keeping,
            "kept_pending_manual_restore",
        )
        .inspect_err(|_| {
            Self::retire_kept_durably(input, &experiment.experiment_id);
        })
    }

    pub(super) fn record_kept_durably(
        input: &LiveExperimentManagerInput<'_>,
        experiment: &LiveExperiment,
        kept_unix_nanos: u128,
        restore_acknowledged: bool,
    ) -> anyhow::Result<()> {
        if input.simulate_action_effects && input.controller_journal_path.is_none() {
            return Ok(());
        }
        let worker_managed = worker_managed(input, experiment);
        let worker_plan_json = worker_managed
            .then(|| {
                let request = crate::daemon::privilege::CandidatePlanRequest::from_candidate(
                    experiment.candidate.clone(),
                    crate::audit::unix_nanos_now(),
                );
                crate::daemon::privilege::PrivilegedWorkerCandidatePlan::from_plan_request(&request)
            })
            .and_then(|plan| serde_json::to_string(&plan).ok());
        record_kept(
            &kept_ledger_path(&controller_journal_path(input)),
            KeptLedgerEntry {
                boot_id: stutter_core::boot::current_boot_id().ok(),
                experiment_id: experiment.experiment_id.clone(),
                action_id: experiment.action_id(),
                candidate: experiment.candidate.profile_name().to_owned(),
                rollback_token: experiment.rollback.clone(),
                mode: Some(experiment.mode),
                safety_class: Some(experiment.safety_class.clone()),
                worker_managed: Some(worker_managed),
                worker_plan_json,
                kept_unix_nanos,
                restore_acknowledged,
            },
        )
    }

    pub(super) fn retire_kept_durably(
        input: &LiveExperimentManagerInput<'_>,
        experiment_id: &crate::autotune::experiment::ExperimentId,
    ) -> bool {
        retire_kept(
            &kept_ledger_path(&controller_journal_path(input)),
            experiment_id,
        )
        .inspect_err(|error| {
            log::warn!("kept_ledger_retire_failed experiment_id={experiment_id}: {error:#}");
        })
        .is_ok()
    }

    /// Roll back every kept action through the same executor an experiment uses. A failure keeps
    /// the action (and its ledger entry) so nothing applied is ever forgotten.
    pub(crate) fn release_kept_actions_with_executor<E: LiveExperimentActionExecutor + ?Sized>(
        input: &LiveExperimentManagerInput<'_>,
        profile: &mut ActiveProfileState,
        observation: &AutotuneObservation,
        reason: &str,
        executor: &mut E,
    ) -> KeptRelease {
        let mut release = KeptRelease::default();
        let groups: Vec<_> = profile.kept_actions().map(|(group, _)| *group).collect();
        for group in groups {
            let Some(kept) = profile.kept_actions.get(group).cloned() else {
                continue;
            };
            let experiment = LiveExperiment {
                experiment_id: kept.experiment_id.clone(),
                candidate: kept.candidate.clone(),
                safety_class: kept.candidate.safety_class(),
                mode: input.mode,
                baseline_score: kept.baseline_score.clone(),
                baseline_signals: ObjectiveSignals::default(),
                baseline_active_config: kept.baseline_active_config.clone(),
                applied_unix_nanos: kept.kept_unix_nanos,
                washout_until_unix_nanos: kept.kept_unix_nanos,
                measure_until_unix_nanos: kept.kept_unix_nanos,
                rollback: kept.rollback.clone(),
            };
            // Simulated effects never reached the host, so there is nothing to restore. A single-use token the worker
            // has answered is not sent again; only the read-back is repeated.
            let (read_back, all_listed) = with_token_tasks(observation, &experiment.rollback);
            let result = if input.simulate_action_effects {
                Ok(None)
            } else if kept.restore_acknowledged
                && (worker_managed(input, &experiment) || restore_file_gone(&experiment.rollback))
            {
                Ok(executor.observe_restored(&read_back))
            } else {
                executor.rollback_candidate(input, &experiment, &read_back)
            };
            // An acknowledgement restores nothing by itself.
            let verify_result = match &result {
                Err(_) => None,
                Ok(_) if input.simulate_action_effects => Some("rollback_simulated"),
                Ok(after) => Some({
                    let exits = executor.exited_tasks(&experiment.rollback);
                    let restored = restoration(&experiment, after.as_ref(), observation, &exits);
                    match covering(restored, all_listed || exits.nothing_left) {
                        Restoration::Verified(_) => "rollback_verified",
                        Restoration::Exited => "rollback_completed_target_exited",
                        Restoration::Unresolved(_) => UNVERIFIED,
                    }
                }),
            };
            let success = verify_result.is_some_and(|result| result != UNVERIFIED);
            let message = match (&result, verify_result) {
                (Err(error), _) => format!("kept action release failed: {reason}: {error:#}"),
                (Ok(_), Some(verified)) if success => {
                    format!("kept action released ({verified}): {reason}")
                }
                (Ok(_), _) => format!("kept action release not proved ({UNVERIFIED}): {reason}"),
            };
            // A release tried again that still proves nothing is the same event, not another one for the log.
            if !(kept.restore_acknowledged && verify_result == Some(UNVERIFIED)) {
                write_release_audit(input, &experiment, success, message);
            }
            if verify_result == Some(UNVERIFIED) {
                if let Some(held) = profile.kept_actions.get_mut(group) {
                    held.restore_acknowledged = true;
                }
                if let Err(error) =
                    Self::record_kept_durably(input, &experiment, kept.kept_unix_nanos, true)
                {
                    log::error!("unverified release not recorded in the ledger: {error:#}");
                }
                mark_journal_if_it_names(input, &experiment, observation);
                release.failed += 1;
            } else if let Some(verify_result) = verify_result {
                // Restored, but a ledger entry that stays would be replayed at the next start: the release is not
                // settled, the action stays held so that a later release retires it, and the caller hears it.
                let retired = Self::retire_kept_durably(input, &kept.experiment_id);
                close_journal_if_it_names(input, &experiment, observation, verify_result);
                if retired {
                    release.restored += 1;
                    profile.kept_actions.remove(group);
                } else {
                    release.failed += 1;
                }
            } else {
                release.failed += 1;
            }
        }
        release
    }
}

const UNVERIFIED: &str = "rollback_acknowledged_unverified";

/// The journal stops saying the action is kept and says that its restore is not proved.
fn mark_journal_if_it_names(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
    observation: &AutotuneObservation,
) {
    if !journal_names(input, experiment) {
        return;
    }
    if let Err(error) = write_controller_journal_phase_for_live_experiment(
        input,
        experiment,
        observation,
        ControllerJournalState::Faulted,
        UNVERIFIED,
    ) {
        log::warn!("controller_journal_faulted_failed after kept release: {error:#}");
    }
}

/// Whether the journal still speaks of this experiment's applied action.
fn journal_names(input: &LiveExperimentManagerInput<'_>, experiment: &LiveExperiment) -> bool {
    read_controller_journal(&controller_journal_path(input)).is_ok_and(|record| {
        matches!(
            record.state(),
            ControllerJournalState::Keeping | ControllerJournalState::Faulted
        ) && record.rollback_token() == Some(&experiment.rollback)
    })
}

/// The journal keeps a `Keeping` record for the latest kept action. Once that action is restored, the journal says so
/// (the record every reader of an experiment's history ends on) and is then cleared, since a `Keeping` record would only
/// make startup recovery restore it a second time. A journal that names another experiment is left as it is.
fn close_journal_if_it_names(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
    observation: &AutotuneObservation,
    verify_result: &str,
) {
    let path = controller_journal_path(input);
    if !journal_names(input, experiment) {
        return;
    }

    if let Err(error) = write_controller_journal_phase_for_live_experiment(
        input,
        experiment,
        observation,
        ControllerJournalState::Reverted,
        verify_result,
    ) {
        log::warn!("controller_journal_reverted_failed after kept release: {error:#}");
    }
    if let Err(error) = write_controller_journal_clean(&path) {
        log::warn!("controller_journal_clear_failed after kept release: {error:#}");
    }
}

fn write_release_audit(
    input: &LiveExperimentManagerInput<'_>,
    experiment: &LiveExperiment,
    success: bool,
    message: String,
) {
    let path = input
        .audit_path
        .clone()
        .unwrap_or_else(crate::audit::default_audit_log_path);
    let event = AuditEvent {
        schema_version: crate::audit::AUDIT_SCHEMA_VERSION,
        unix_nanos: crate::audit::unix_nanos_now(),
        command: "autotune-kept-release".to_owned(),
        action_id: Some(experiment.action_id()),
        safety_class: Some(experiment.safety_class.clone()),
        dry_run: false,
        success,
        affected_tasks: experiment.rollback.affected_tasks(),
        restore_path: experiment.rollback.restore_path().cloned(),
        action_phase: None,
        error_category: None,
        operation: Some(experiment.candidate.operation_kind()),
        message,
    };
    if let Err(error) = append_audit_event_to_path(&path, &event) {
        log::warn!("kept_release_audit_failed: {error:#}");
    }
}
