use super::{
    ObjectiveComparisonInput,
    common::{
        fell_beyond_noise, improved_count_with_generic_guard, improved_with_generic_guard,
        objective_regressed,
    },
};
use crate::autotune::comparison::ExperimentResult;

pub(super) fn compare(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    let baseline_degraded = input.baseline_signals.thermal_degraded.unwrap_or(false);
    let candidate_degraded = input.candidate_signals.thermal_degraded.unwrap_or(false);
    let baseline_throttles = input.baseline_signals.thermal_throttle_count.unwrap_or(0);
    let candidate_throttles = input.candidate_signals.thermal_throttle_count.unwrap_or(0);

    if candidate_degraded && !baseline_degraded || candidate_throttles > baseline_throttles {
        return objective_regressed(&input);
    }

    if baseline_degraded && !candidate_degraded || candidate_throttles < baseline_throttles {
        // Leaving the degraded state is a whole improvement; otherwise the throttle count says how much.
        if baseline_degraded && !candidate_degraded {
            return improved_with_generic_guard(generic_score_result, 1.0, 0.0);
        }
        // A score that says harm stands whatever the count's noise.
        if !matches!(
            generic_score_result,
            ExperimentResult::Regressed { .. } | ExperimentResult::Invalid { .. }
        ) && !fell_beyond_noise((baseline_throttles, candidate_throttles))
        {
            return ExperimentResult::Inconclusive {
                reason: "thermal throttle count fell within its noise".to_owned(),
            };
        }
        return improved_count_with_generic_guard(
            generic_score_result,
            baseline_throttles,
            candidate_throttles,
        );
    }

    ExperimentResult::Inconclusive {
        reason: "thermal objective primary signal did not improve".to_owned(),
    }
}
