//! The typed record of one objective comparison, kept with the experiment's history so a
//! campaign recomputes keep/revert from the recorded populations instead of parsing text.
use serde::{Deserialize, Serialize};

use super::{
    ObjectiveComparisonInput, ObjectiveKind, ObjectiveSignals,
    decision::{ObjectiveDecision, ObjectiveOutcome},
    explain_for_objective,
};
use crate::autotune::{comparison::ExperimentDataQuality, experiment::WindowScore};

/// How far a replayed percentage may differ from the recorded one, for the trip through text.
const PERCENT_TOLERANCE: f64 = 1e-6;

/// What the comparison read besides the signals.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ComparisonInputs {
    pub baseline: WindowScore,
    pub candidate: WindowScore,
    pub data_quality: ExperimentDataQuality,
    pub target_disappeared: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ObjectiveEvidence {
    pub objective: ObjectiveKind,
    pub baseline_signals: ObjectiveSignals,
    pub candidate_signals: ObjectiveSignals,
    pub decision: ObjectiveDecision,
    /// Absent from histories written before the comparison could be replayed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inputs: Option<ComparisonInputs>,
}

impl ObjectiveEvidence {
    /// Compare, and keep everything the comparison read.
    pub fn compare(input: ObjectiveComparisonInput<'_>) -> Self {
        Self {
            objective: input.objective,
            baseline_signals: input.baseline_signals.clone(),
            candidate_signals: input.candidate_signals.clone(),
            inputs: Some(ComparisonInputs {
                baseline: input.baseline.clone(),
                candidate: input.candidate.clone(),
                data_quality: input.data_quality,
                target_disappeared: input.target_disappeared,
            }),
            decision: explain_for_objective(input),
        }
    }

    /// Whether the production comparison, run again on the recorded inputs, reaches the recorded decision.
    pub fn replays(&self) -> bool {
        let Some(inputs) = &self.inputs else {
            return false;
        };
        let again = explain_for_objective(ObjectiveComparisonInput {
            objective: self.objective,
            baseline: &inputs.baseline,
            candidate: &inputs.candidate,
            baseline_signals: &self.baseline_signals,
            candidate_signals: &self.candidate_signals,
            data_quality: inputs.data_quality,
            target_disappeared: inputs.target_disappeared,
        });
        let close = |a: f64, b: f64| (a - b).abs() <= PERCENT_TOLERANCE;
        let outcome = match (&again.outcome, &self.decision.outcome) {
            (
                ObjectiveOutcome::Improved {
                    improvement_percent: a,
                },
                ObjectiveOutcome::Improved {
                    improvement_percent: b,
                },
            )
            | (
                ObjectiveOutcome::Regressed {
                    regression_percent: a,
                },
                ObjectiveOutcome::Regressed {
                    regression_percent: b,
                },
            ) => close(*a, *b),
            (again, recorded) => again == recorded,
        };
        outcome
            && again.primary_signal.name == self.decision.primary_signal.name
            && again.guard_failures.len() == self.decision.guard_failures.len()
    }

    /// Whether the recorded decision is an improvement.
    pub fn improved(&self) -> bool {
        matches!(self.decision.outcome, ObjectiveOutcome::Improved { .. })
    }
}
