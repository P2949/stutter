use anyhow::Context;

use super::{AutotuneRuntime, planning::plan_has_deny_reason};
use crate::{
    actions::RollbackToken,
    autotune::{
        active_config::{ActiveConfigMatch, ActiveConfigMatchInput},
        controller_journal,
        decision::AutotuneDecision,
        experiment::ExperimentId,
        external_mutation::{
            ExternalMutationRecoveryDecision, recovery_decision_for_active_experiment,
            recovery_decision_for_kept_action,
        },
        observation::AutotuneObservation,
        planner::CandidateDenyReason,
        planning::candidate::CandidateAction,
        state::ControllerPhase,
    },
};

impl AutotuneRuntime {
    pub(super) fn active_experiment_external_mutation_decision(
        &mut self,
        observation: &AutotuneObservation,
    ) -> Option<AutotuneDecision> {
        let snapshot = observation.active_config_snapshot.as_ref()?;

        let (experiment_id, candidate_name, active_match, simulated_fake_candidate) = {
            let experiment = self.live_experiments.current_experiment()?;
            let active_config_input = ActiveConfigMatchInput {
                snapshot,
                active_tasks: &observation.active_tasks,
            };

            (
                experiment.experiment_id.clone(),
                experiment.candidate.candidate_name().to_owned(),
                experiment
                    .candidate
                    .matches_applied_config(&experiment.rollback, active_config_input),
                self.config.simulate_action_effects
                    && matches!(&experiment.candidate, CandidateAction::Fake { .. }),
            )
        };

        let decision = recovery_decision_for_active_experiment(
            self.config.daemon_config.autotune.external_mutation_policy,
        );

        let reason = match active_match {
            ActiveConfigMatch::Matches { .. } => {
                return None;
            }
            ActiveConfigMatch::Differs { expected, actual } => {
                format!(
                    "external_mutation_detected: active experiment {candidate_name} no longer matches live state; expected {expected}; actual {actual}; recovery_decision={}",
                    decision.reason_code()
                )
            }
            ActiveConfigMatch::Unknown { summary } => {
                // Fake candidates have no concrete active-config footprint, so their
                // matches_active_config() result is always Unknown. In simulated-action
                // mode this is expected test/dev behavior, not an unverifiable live
                // system state. Real candidates must not take this bypass.
                if simulated_fake_candidate {
                    return None;
                }

                format!(
                    "active_config_unknown: active experiment {candidate_name} live state could not be verified; summary={summary}; recovery_decision={}",
                    decision.reason_code()
                )
            }
        };

        if reason.starts_with("active_config_unknown:") {
            log::warn!("{reason}");
        }

        Some(self.active_experiment_recovery_decision(experiment_id, reason, decision))
    }

    fn active_experiment_recovery_decision(
        &mut self,
        experiment_id: ExperimentId,
        reason: String,
        decision: ExternalMutationRecoveryDecision,
    ) -> AutotuneDecision {
        match decision {
            ExternalMutationRecoveryDecision::RestoreExpectedState => AutotuneDecision::Revert {
                experiment_id,
                reason,
            },
            ExternalMutationRecoveryDecision::AcceptExternalMutationAndResync => {
                let active = self.live_experiments.current_experiment().cloned();
                if let Some(experiment) = active.as_ref()
                    && let Err(error) = self.retire_active_experiment_for_resync(experiment)
                {
                    return AutotuneDecision::Fault {
                        reason: format!(
                            "external_mutation_retirement_failed: active experiment token remains recoverable: {error:#}"
                        ),
                    };
                }
                let abandoned = self.live_experiments.abandon_current_for_external_resync();
                self.controller.state.active_experiment = None;
                self.controller.state.phase = ControllerPhase::Observing;
                AutotuneDecision::Noop {
                    reason: format!(
                        "{reason}; abandoned_active_experiment={}",
                        abandoned.is_some()
                    ),
                }
            }
            ExternalMutationRecoveryDecision::FaultRequireManualRestore
            | ExternalMutationRecoveryDecision::AbandonKeptAction => {
                AutotuneDecision::Fault { reason }
            }
        }
    }

    pub(super) fn plan_external_mutation_recovery_decision(&mut self) -> Option<AutotuneDecision> {
        let plan = self.last_plan_result.as_ref()?;
        let has_kept_drift =
            plan_has_deny_reason(plan, CandidateDenyReason::KeptActionNoLongerActive);
        let has_active_drift =
            plan_has_deny_reason(plan, CandidateDenyReason::ExternalMutationDetected);

        if has_active_drift {
            let decision = recovery_decision_for_active_experiment(
                self.config.daemon_config.autotune.external_mutation_policy,
            );
            return Some(match decision {
                ExternalMutationRecoveryDecision::RestoreExpectedState => {
                    if let Some(experiment) = self.live_experiments.current_experiment() {
                        AutotuneDecision::Revert {
                            experiment_id: experiment.experiment_id.clone(),
                            reason: format!(
                                "external_mutation_detected: active experiment drifted; recovery_decision={}",
                                decision.reason_code()
                            ),
                        }
                    } else {
                        AutotuneDecision::Fault {
                            reason: "external_mutation_detected: active experiment drifted but no current experiment was available for rollback".to_owned(),
                        }
                    }
                }
                ExternalMutationRecoveryDecision::AcceptExternalMutationAndResync => {
                    let active = self.live_experiments.current_experiment().cloned();
                    if let Some(experiment) = active.as_ref()
                        && let Err(error) = self.retire_active_experiment_for_resync(experiment)
                    {
                        return Some(AutotuneDecision::Fault {
                            reason: format!(
                                "external_mutation_retirement_failed: active experiment token remains recoverable: {error:#}"
                            ),
                        });
                    }
                    let abandoned = self.live_experiments.abandon_current_for_external_resync();
                    self.controller.state.active_experiment = None;
                    self.controller.state.phase = ControllerPhase::Observing;
                    AutotuneDecision::Noop {
                        reason: format!(
                            "external_mutation_detected: accepted external active-experiment mutation and resynced controller state; abandoned_active_experiment={}",
                            abandoned.is_some()
                        ),
                    }
                }
                ExternalMutationRecoveryDecision::FaultRequireManualRestore
                | ExternalMutationRecoveryDecision::AbandonKeptAction => AutotuneDecision::Fault {
                    reason: format!(
                        "external_mutation_detected: active experiment drifted; recovery_decision={}",
                        decision.reason_code()
                    ),
                },
            });
        }

        if has_kept_drift {
            let decision = recovery_decision_for_kept_action(
                self.config.daemon_config.autotune.external_mutation_policy,
            );
            return Some(match decision {
                ExternalMutationRecoveryDecision::AbandonKeptAction => {
                    // Only what drifted is given up. A kept action still in force stays kept.
                    let Some(snapshot) = self.last_observation.active_config_snapshot.as_ref()
                    else {
                        return Some(AutotuneDecision::Fault {
                            reason: "kept_action_no_longer_active: no live state to tell which kept action drifted".to_owned(),
                        });
                    };
                    let live = ActiveConfigMatchInput {
                        snapshot,
                        active_tasks: &self.last_observation.active_tasks,
                    };
                    let kept: Vec<_> = self
                        .controller
                        .active_profile_state
                        .kept_actions()
                        .map(|(_, kept)| kept.clone())
                        .filter(|kept| {
                            matches!(
                                kept.candidate.matches_applied_config(&kept.rollback, live),
                                ActiveConfigMatch::Differs { .. }
                            )
                        })
                        .collect();
                    if let Err(error) = self.retire_kept_actions_for_resync(&kept) {
                        return Some(AutotuneDecision::Fault {
                            reason: format!(
                                "external_mutation_retirement_failed: kept actions remain recoverable: {error:#}"
                            ),
                        });
                    }
                    let abandoned = kept.len();
                    AutotuneDecision::Noop {
                        reason: format!(
                            "kept_action_no_longer_active: accepted external mutation and abandoned kept action state; recovery_decision={} abandoned_kept_actions={abandoned}",
                            decision.reason_code()
                        ),
                    }
                }
                ExternalMutationRecoveryDecision::FaultRequireManualRestore
                | ExternalMutationRecoveryDecision::RestoreExpectedState
                | ExternalMutationRecoveryDecision::AcceptExternalMutationAndResync => {
                    AutotuneDecision::Fault {
                        reason: format!(
                            "kept_action_no_longer_active: kept action drifted; recovery_decision={}; it stays in the kept ledger (resync-state does not retire it); restore manually",
                            decision.reason_code()
                        ),
                    }
                }
            });
        }

        None
    }

    fn settle_external_token(
        &self,
        candidate: &CandidateAction,
        token: &RollbackToken,
    ) -> anyhow::Result<()> {
        let service = super::tick::resolve_privileged_action_service(&self.config)?;
        let Some(service) = service.as_service() else {
            anyhow::ensure!(
                self.config.simulate_action_effects,
                "external resync has no privileged rollback service"
            );
            return Ok(());
        };
        service.rollback(crate::daemon::privilege::RollbackRequest {
            candidate: candidate.clone(),
            token: token.clone(),
            policy: self.config.daemon_policy.clone(),
            context: Default::default(),
        })?;
        Ok(())
    }

    fn retire_active_experiment_for_resync(
        &self,
        experiment: &crate::autotune::live_experiment::LiveExperiment,
    ) -> anyhow::Result<()> {
        if !experiment.candidate.is_mutation_provider() {
            return Ok(());
        }
        let journal = self
            .config
            .controller_journal_path
            .as_deref()
            .context("active mutation has no configured durable controller journal")?;
        if self.worker_managed_token(&experiment.safety_class) {
            self.settle_external_token(&experiment.candidate, &experiment.rollback)?;
        } else {
            settle_in_process_token(&experiment.rollback)?;
        }
        // An unproved rollback left a ledger entry; kept, the next start would act on the accepted token again.
        crate::autotune::kept_ledger::retire_kept(
            &crate::autotune::kept_ledger::kept_ledger_path(journal),
            &experiment.experiment_id,
        )
        .context("token settled but its durable kept ledger entry remains")?;
        controller_journal::write_controller_journal_clean(journal)
            .context("failed to durably clear retired active controller journal")
            .map(|_| ())
    }

    /// Each token is settled and its ledger entry retired before the next, so a later failure can
    /// never leave an already accepted mutation to be replayed. Every action is attempted.
    pub(super) fn retire_kept_actions_for_resync(
        &mut self,
        kept: &[crate::autotune::kept::KeptCandidateState],
    ) -> anyhow::Result<()> {
        let has_mutation = kept
            .iter()
            .any(|action| action.candidate.is_mutation_provider());
        let journal = self.config.controller_journal_path.clone();
        anyhow::ensure!(
            !has_mutation || journal.is_some(),
            "kept mutation has no configured durable controller journal"
        );
        let mut failures = Vec::new();
        for action in kept {
            match self.retire_kept_action(action, journal.as_deref()) {
                Ok(()) => self
                    .controller
                    .active_profile_state
                    .forget_kept_action(&action.experiment_id),
                Err(error) => failures.push(format!("{}: {error:#}", action.experiment_id)),
            }
        }
        anyhow::ensure!(failures.is_empty(), "{}", failures.join("; "));
        Ok(())
    }

    fn retire_kept_action(
        &self,
        action: &crate::autotune::kept::KeptCandidateState,
        journal: Option<&std::path::Path>,
    ) -> anyhow::Result<()> {
        if action.candidate.is_mutation_provider() {
            if self.worker_managed_token(&action.candidate.safety_class()) {
                self.settle_external_token(&action.candidate, &action.rollback)?;
            } else {
                settle_in_process_token(&action.rollback)?;
            }
        }
        if let Some(journal) = journal {
            let ledger = crate::autotune::kept_ledger::kept_ledger_path(journal);
            crate::autotune::kept_ledger::retire_kept(&ledger, &action.experiment_id)
                .context("token retired but its durable kept ledger entry remains")?;
        }
        Ok(())
    }

    fn worker_managed_token(&self, safety_class: &crate::actions::SafetyClass) -> bool {
        self.config.daemon_config.autotune.worker_only_mutation
            || (self.config.mode() == crate::daemon::policy::DaemonMode::ApplyMediumRisk
                && *safety_class > crate::actions::SafetyClass::ReversibleLowRisk)
    }

    pub(super) fn rollback_live_experiment(
        &mut self,
        now_unix_nanos: u128,
        reason: &str,
    ) -> anyhow::Result<()> {
        let Some(experiment_id) = self.live_experiments.current_experiment_id() else {
            log::warn!("rollback_live_experiment requested without active experiment: {reason}");
            return Ok(());
        };
        let mut observation = self.last_observation.clone();
        observation.now_unix_nanos = now_unix_nanos;
        // The last observation predates this revert: a workload that has exited since (the usual
        // reason a session stops) has no tasks left to verify the rollback against.
        if self
            .config
            .tree_pid()
            .is_some_and(|pid| !process_is_live(pid))
        {
            observation.target_present = false;
        }
        let decision = AutotuneDecision::Revert {
            experiment_id,
            reason: reason.to_owned(),
        };
        self.live_experiments.external_abort = true;
        let result = self.apply_decision_side_effects(&observation, &decision, reason);
        self.live_experiments.external_abort = false;
        result
    }
}

/// Whether `pid` is a running process (a zombie is not).
fn process_is_live(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|stat| {
            stat.rsplit_once(')')
                .map(|(_, rest)| rest.trim_start().chars().next())
        })
        .flatten()
        .is_some_and(|state| state != 'Z' && state != 'X')
}

/// A token applied by this process. Only the affinity restore file outlives the journal and the kept ledger,
/// so only its records can be replayed by a later restore.
fn settle_in_process_token(token: &RollbackToken) -> anyhow::Result<()> {
    let RollbackToken::CpuAffinityRestoreFile { path, applied, .. } = token else {
        return Ok(());
    };
    let tasks: Vec<_> = applied
        .iter()
        .map(|task| (task.tid, task.task_starttime_ticks))
        .collect();
    crate::profile_restore::settle_and_forget(path, &tasks)
}

#[cfg(test)]
mod liveness_tests {
    use super::process_is_live;

    #[test]
    fn a_running_process_is_live_and_a_missing_one_is_not() {
        assert!(process_is_live(std::process::id()));
        assert!(!process_is_live(u32::MAX - 1));
    }
}
