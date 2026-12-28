use super::{
    ObjectiveComparisonInput, ObjectiveSignalQuality,
    common::{improved_count_with_generic_guard, improved_with_generic_guard, objective_regressed},
};
use crate::autotune::comparison::ExperimentResult;

pub(super) fn compare(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    let baseline_count = input.baseline_signals.block_io_overlap_count.unwrap_or(0);
    let candidate_count = input.candidate_signals.block_io_overlap_count.unwrap_or(0);
    let baseline_worst = input
        .baseline_signals
        .block_io_worst_latency_ns
        .unwrap_or(0);
    let candidate_worst = input
        .candidate_signals
        .block_io_worst_latency_ns
        .unwrap_or(0);

    if candidate_count > baseline_count || candidate_worst > baseline_worst {
        return objective_regressed(&input);
    }

    // An attribution that was only approximated can count against a candidate, never for it.
    if [input.baseline_signals, input.candidate_signals]
        .iter()
        .any(|signals| {
            signals.signal_quality.block_io_overlap == ObjectiveSignalQuality::Approximate
        })
    {
        return ExperimentResult::Inconclusive {
            reason: "block overlap attribution is approximate".to_owned(),
        };
    }

    if candidate_count < baseline_count
        || (candidate_count == baseline_count && candidate_worst < baseline_worst)
    {
        // The count is the primary; the worst case decides only when the counts are equal.
        if candidate_count < baseline_count {
            return improved_count_with_generic_guard(
                generic_score_result,
                baseline_count,
                candidate_count,
            );
        }
        return improved_with_generic_guard(
            generic_score_result,
            baseline_worst as f64,
            candidate_worst as f64,
        );
    }

    ExperimentResult::Inconclusive {
        reason: "block I/O objective primary signal did not improve".to_owned(),
    }
}
