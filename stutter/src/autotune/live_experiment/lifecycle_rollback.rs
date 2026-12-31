use super::*;
use crate::autotune::{
    comparison::{
        DEFAULT_SCORE_COMPARISON_CONFIG, ExperimentDataQuality, ScoreComparisonInput,
        compare_scores_with_config,
    },
    live_experiment::{
        kept_rollback::{restore_file_gone, worker_managed},
        restoration::Exits,
        rollback::{Restoration, covering, restoration, with_token_tasks},
    },
    objective::{
        FRAME_MINIMUM_SAMPLES, ObjectiveComparisonInput, ObjectiveKind, ObjectiveSignalQuality,
        explain_for_objective,
    },
    quality::OnlineDataQuality,
};

/// Whether what the session measured while the candidate was applied is worse than its baseline.
/// Whether the window held what the candidate is judged by: a frame-pacing trial with no trusted frames measured
/// nothing, whatever the rest of the window says.
fn objective_was_observed(objective: ObjectiveKind, observation: &AutotuneObservation) -> bool {
    let signals = &observation.objective_signals;
    objective != ObjectiveKind::GameFramePacing
        || (signals.signal_quality.frame_pacing == ObjectiveSignalQuality::Direct
            && signals.frame_samples.unwrap_or(0) >= FRAME_MINIMUM_SAMPLES)
}

fn measured_harm(experiment: &LiveExperiment, observation: &AutotuneObservation) -> bool {
    let candidate = observation.to_window_score();
    let result = if experiment.candidate.objective() == ObjectiveKind::StutterScore {
        compare_scores_with_config(
            ScoreComparisonInput {
                baseline: &experiment.baseline_score,
                candidate: &candidate,
                data_quality: ExperimentDataQuality::High,
                target_disappeared: false,
            },
            &DEFAULT_SCORE_COMPARISON_CONFIG,
            None,
        )
    } else {
        explain_for_objective(ObjectiveComparisonInput {
            objective: experiment.candidate.objective(),
            baseline: &experiment.baseline_score,
            candidate: &candidate,
            baseline_signals: &experiment.baseline_signals,
            candidate_signals: &observation.objective_signals,
            data_quality: ExperimentDataQuality::High,
            target_disappeared: false,
        })
        .experiment_result()
    };
    matches!(result, ExperimentResult::Regressed { .. })
}

impl LiveExperimentManager {
    pub(crate) fn rollback_active_experiment_with_executor<
        E: LiveExperimentActionExecutor + ?Sized,
    >(
        &mut self,
        input: &LiveExperimentManagerInput<'_>,
        controller_state: &mut ControllerRuntimeState,
        observation: &AutotuneObservation,
        now_unix_nanos: u128,
        reason: &str,
        executor: &mut E,
    ) -> anyhow::Result<LiveExperimentOutcome> {
        let Some(experiment) = self.current.take() else {
            return Ok(LiveExperimentOutcome::noop());
        };

        if let Err(err) = write_controller_journal_phase_for_live_experiment(
            input,
            &experiment,
            observation,
            ControllerJournalState::Reverting,
            "rollback_in_progress",
        ) {
            self.current = Some(experiment);
            return Err(err);
        }

        // A single-use token the worker has answered is not sent again; only the read-back is repeated.
        let acknowledged = self.restore_acknowledged.as_ref() == Some(&experiment.experiment_id);
        let mut all_listed = true;
        let (post_rollback_active_config, exits) = if input.simulate_action_effects {
            (None, Exits::default())
        } else {
            let (read_back, listed) = with_token_tasks(observation, &experiment.rollback);
            all_listed = listed;
            let snapshot = if acknowledged
                && (worker_managed(input, &experiment) || restore_file_gone(&experiment.rollback))
            {
                executor.observe_restored(&read_back)
            } else {
                match executor.rollback_candidate(input, &experiment, &read_back) {
                    Ok(snapshot) => snapshot,
                    Err(err) => {
                        self.current = Some(experiment);
                        return Err(err);
                    }
                }
            };
            self.restore_acknowledged = Some(experiment.experiment_id.clone());
            (snapshot, executor.exited_tasks(&experiment.rollback))
        };

        let restored = (!input.simulate_action_effects).then(|| {
            covering(
                restoration(
                    &experiment,
                    post_rollback_active_config.as_ref(),
                    observation,
                    &exits,
                ),
                all_listed || exits.nothing_left,
            )
        });
        let exited = matches!(restored, Some(Restoration::Exited));
        if let Some(Restoration::Verified(verification) | Restoration::Unresolved(verification)) =
            &restored
        {
            log_rollback_verification(&experiment, verification);
            if !verification.verified {
                // The obligation outlives this process: the ledger holds it until the restore is proved.
                if let Err(error) =
                    Self::record_kept_durably(input, &experiment, observation.now_unix_nanos, true)
                {
                    log::error!("unverified rollback not recorded in the ledger: {error:#}");
                }
                let verify_result = format!(
                    "{} expected={} actual={}",
                    verification.reason_code, verification.expected, verification.actual
                );
                let faulted_write = write_controller_journal_phase_for_live_experiment(
                    input,
                    &experiment,
                    observation,
                    ControllerJournalState::Faulted,
                    &verify_result,
                );
                #[cfg(test)]
                let faulted_write = if self.fail_faulted_persistence_for_tests {
                    Err(anyhow::anyhow!("injected Faulted persistence failure"))
                } else {
                    faulted_write
                };
                if let Err(error) = faulted_write {
                    // As for the Reverted write below: the durable state is unknown, so the token is kept.
                    self.current = Some(experiment);
                    return Err(error);
                }

                controller_state.record_candidate_result(ControllerCandidateResultInput {
                    candidate: &experiment.candidate,
                    observation,
                    cpu_topology_signature: None,
                    result: CandidateMemoryResult::Faulted,
                    diagnostic_baseline_raw_score_total: Some(
                        experiment.baseline_score.score.total,
                    ),
                    diagnostic_current_raw_score_total: Some(observation.score.total),
                    rollback_reason: Some(format!(
                        "rollback verification failed: {} expected={} actual={}",
                        verification.reason_code, verification.expected, verification.actual
                    )),
                    cooldown_expires_unix_nanos: Some(
                        now_unix_nanos.saturating_add(
                            input.controller_policy.cooldown_after_fault.as_nanos(),
                        ),
                    ),
                });

                let cooldown_until_unix_nanos = now_unix_nanos
                    .saturating_add(input.controller_policy.cooldown_after_fault.as_nanos());
                let history_context = LiveExperimentHistoryContext {
                    experiment_id: experiment.experiment_id.clone(),
                    action_id: experiment.action_id(),
                    candidate_name: experiment.candidate.profile_name().to_owned(),
                    action_kind: experiment.candidate.action_kind().to_owned(),
                    mode: experiment.mode,
                    safety_class: experiment.safety_class.clone(),
                    score_before: Some(experiment.baseline_score.clone()),
                    score_after: Some(window_score_from_observation(observation)),
                    rollback_performed: true,
                    rollback_policy: format!(
                        "rollback-verification-failed:{}",
                        verification.reason_code
                    ),
                    cooldown_until_unix_nanos: Some(cooldown_until_unix_nanos),
                    manual_restore_command: Some(input.manual_restore_command.to_owned()),
                    objective_evidence: self
                        .pending_objective_evidence
                        .take()
                        .or_else(|| Some(objective_evidence_for(&experiment, observation))),
                };

                controller_state
                    .enter_cooldown_after_fault(&input.controller_policy, now_unix_nanos);
                self.current = Some(experiment);

                return Ok(LiveExperimentOutcome::with_history(
                    LiveExperimentEvent::Faulted,
                    history_context,
                ));
            }
        }

        let verify_result = if input.simulate_action_effects {
            "rollback_simulated"
        } else if exited {
            "rollback_completed_target_exited"
        } else {
            "rollback_verified"
        };
        let write_reverted = || {
            write_controller_journal_phase_for_live_experiment(
                input,
                &experiment,
                observation,
                ControllerJournalState::Reverted,
                verify_result,
            )
        };
        #[cfg(test)]
        let terminal_write = if self.fail_reverted_persistence_for_tests {
            Err(anyhow::anyhow!(
                "injected final Reverted persistence failure"
            ))
        } else {
            write_reverted()
        };
        #[cfg(not(test))]
        let terminal_write = write_reverted();
        if let Err(error) = terminal_write {
            // The action may already be restored, but the durable terminal state is unknown.
            // Keep the rollback token and active journal authority so recovery can reconcile it.
            self.current = Some(experiment);
            return Err(error);
        }

        // An obligation recorded by an earlier, unverified attempt is met.
        // Left in the ledger, a met obligation would be replayed by the next start over whatever is set by then, so the
        // experiment stays current until the entry is gone.
        if acknowledged && !Self::retire_kept_durably(input, &experiment.experiment_id) {
            self.current = Some(experiment);
            anyhow::bail!("rollback verified, but its ledger entry could not be retired");
        }
        self.restore_acknowledged = None;

        // Only a trial the session could actually measure says anything about the candidate: a focus change, suspend,
        // health stop or shutdown is no mark against it.
        let measured = !self.external_abort
            && !crate::autotune::controller::aborted_from_outside(reason)
            && observation.target_present
            && observation.system_health.ok_for_apply
            && !matches!(observation.data_quality, OnlineDataQuality::Low { .. })
            && objective_was_observed(experiment.candidate.objective(), observation);
        let cooldown = if measured {
            controller_state.unsuccessful_trial_cooldown(
                &input.controller_policy,
                experiment.candidate.profile_name(),
            )
        } else {
            input.controller_policy.cooldown_after_revert
        };
        let cooldown_until_unix_nanos = now_unix_nanos.saturating_add(cooldown.as_nanos());

        controller_state.record_candidate_result(ControllerCandidateResultInput {
            candidate: &experiment.candidate,
            observation,
            cpu_topology_signature: None,
            result: if measured && measured_harm(&experiment, observation) {
                CandidateMemoryResult::Reverted
            } else {
                CandidateMemoryResult::Inconclusive
            },
            diagnostic_baseline_raw_score_total: Some(experiment.baseline_score.score.total),
            diagnostic_current_raw_score_total: Some(observation.score.total),
            rollback_reason: Some(reason.to_owned()),
            cooldown_expires_unix_nanos: Some(cooldown_until_unix_nanos),
        });

        let history_context = LiveExperimentHistoryContext {
            experiment_id: experiment.experiment_id.clone(),
            action_id: experiment.action_id(),
            candidate_name: experiment.candidate.profile_name().to_owned(),
            action_kind: experiment.candidate.action_kind().to_owned(),
            mode: experiment.mode,
            safety_class: experiment.safety_class.clone(),
            score_before: Some(experiment.baseline_score.clone()),
            score_after: Some(window_score_from_observation(observation)),
            rollback_performed: true,
            rollback_policy: if input.simulate_action_effects {
                "rollback-simulated".to_owned()
            } else if exited {
                "rollback-performed-target-exited".to_owned()
            } else {
                "rollback-performed-verified".to_owned()
            },
            cooldown_until_unix_nanos: Some(cooldown_until_unix_nanos),
            manual_restore_command: Some(input.manual_restore_command.to_owned()),
            objective_evidence: self
                .pending_objective_evidence
                .take()
                .or_else(|| Some(objective_evidence_for(&experiment, observation))),
        };

        controller_state.enter_cooldown_after_revert(&input.controller_policy, now_unix_nanos);

        Ok(LiveExperimentOutcome::with_history(
            LiveExperimentEvent::Reverted,
            history_context,
        ))
    }
}
