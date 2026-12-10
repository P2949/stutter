use super::*;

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

        let post_rollback_active_config = if input.simulate_action_effects {
            None
        } else {
            match executor.rollback_candidate(input, &experiment, observation) {
                Ok(snapshot) => snapshot,
                Err(err) => {
                    self.current = Some(experiment);
                    return Err(err);
                }
            }
        };

        if !input.simulate_action_effects
            && let Some(verification) = rollback_verification_for_experiment(
                &experiment,
                post_rollback_active_config.as_ref(),
                observation,
            )
        {
            log_rollback_verification(&experiment, &verification);
            if !verification.verified {
                let verify_result = format!(
                    "{} expected={} actual={}",
                    verification.reason_code, verification.expected, verification.actual
                );
                write_controller_journal_phase_for_live_experiment(
                    input,
                    &experiment,
                    observation,
                    ControllerJournalState::Faulted,
                    &verify_result,
                )?;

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

        #[cfg(test)]
        let terminal_write = if self.fail_reverted_persistence_for_tests {
            Err(anyhow::anyhow!(
                "injected final Reverted persistence failure"
            ))
        } else {
            write_controller_journal_phase_for_live_experiment(
                input,
                &experiment,
                observation,
                ControllerJournalState::Reverted,
                if input.simulate_action_effects {
                    "rollback_simulated"
                } else if !observation.target_present {
                    "rollback_completed_target_disappeared_unverified"
                } else {
                    "rollback_verified"
                },
            )
        };
        #[cfg(not(test))]
        let terminal_write = write_controller_journal_phase_for_live_experiment(
            input,
            &experiment,
            observation,
            ControllerJournalState::Reverted,
            if input.simulate_action_effects {
                "rollback_simulated"
            } else if !observation.target_present {
                "rollback_completed_target_disappeared_unverified"
            } else {
                "rollback_verified"
            },
        );
        if let Err(error) = terminal_write {
            // The action may already be restored, but the durable terminal state is unknown.
            // Keep the rollback token and active journal authority so recovery can reconcile it.
            self.current = Some(experiment);
            return Err(error);
        }

        controller_state.record_candidate_result(ControllerCandidateResultInput {
            candidate: &experiment.candidate,
            observation,
            cpu_topology_signature: None,
            result: CandidateMemoryResult::Reverted,
            diagnostic_baseline_raw_score_total: Some(experiment.baseline_score.score.total),
            diagnostic_current_raw_score_total: Some(observation.score.total),
            rollback_reason: Some(reason.to_owned()),
            cooldown_expires_unix_nanos: Some(
                now_unix_nanos
                    .saturating_add(input.controller_policy.cooldown_after_revert.as_nanos()),
            ),
        });

        let cooldown_until_unix_nanos =
            now_unix_nanos.saturating_add(input.controller_policy.cooldown_after_revert.as_nanos());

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
            rollback_policy: if observation.target_present {
                "rollback-performed-verified".to_owned()
            } else {
                "rollback-performed-target-disappeared-unverified".to_owned()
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
