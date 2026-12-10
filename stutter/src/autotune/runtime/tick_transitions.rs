use super::*;

impl AutotuneRuntime {
    pub(super) fn transition_for_decision(
        &mut self,
        decision: &AutotuneDecision,
        reason: &str,
    ) -> anyhow::Result<()> {
        let next = match decision {
            AutotuneDecision::StartExperiment { .. } => AutotuneRuntimePhase::ApplyingCandidate,
            AutotuneDecision::KeepCurrent { .. } => AutotuneRuntimePhase::KeepingCandidate,
            AutotuneDecision::Revert { .. } => AutotuneRuntimePhase::RevertingCandidate,
            AutotuneDecision::Fault { .. } => AutotuneRuntimePhase::Faulted,
            AutotuneDecision::Noop { .. }
            | AutotuneDecision::Suggest { .. }
            | AutotuneDecision::EnterCooldown { .. } => return Ok(()),
        };

        if next == AutotuneRuntimePhase::ApplyingCandidate {
            self.prepare_runtime_phase_for_apply_candidate()?;
        }

        self.transition_runtime_phase(next, format!("applying decision side effect: {reason}"))
    }

    pub(in crate::autotune::runtime) fn prepare_runtime_phase_for_apply_candidate(
        &mut self,
    ) -> anyhow::Result<()> {
        match self.runtime_phase() {
            AutotuneRuntimePhase::Idle => {
                self.transition_runtime_phase(
                    AutotuneRuntimePhase::ObservingBaseline,
                    "preparing direct candidate apply from idle runtime",
                )?;
                self.transition_runtime_phase(
                    AutotuneRuntimePhase::Planning,
                    "preparing direct candidate apply from idle runtime",
                )
            }
            AutotuneRuntimePhase::ObservingBaseline => self.transition_runtime_phase(
                AutotuneRuntimePhase::Planning,
                "preparing candidate apply after observation",
            ),
            _ => Ok(()),
        }
    }

    pub(super) fn transition_for_outcome(
        &mut self,
        event: LiveExperimentEvent,
    ) -> anyhow::Result<()> {
        let next = match event {
            LiveExperimentEvent::Started => AutotuneRuntimePhase::MeasuringCandidate,
            LiveExperimentEvent::Kept
            | LiveExperimentEvent::Reverted
            | LiveExperimentEvent::CooldownEntered => AutotuneRuntimePhase::ObservingBaseline,
            LiveExperimentEvent::Faulted => AutotuneRuntimePhase::Faulted,
            LiveExperimentEvent::Noop => {
                if self.live_experiments.has_active_experiment() {
                    AutotuneRuntimePhase::MeasuringCandidate
                } else {
                    AutotuneRuntimePhase::ObservingBaseline
                }
            }
        };

        self.transition_runtime_phase(next, format!("live experiment outcome {}", event.as_str()))
    }
}
