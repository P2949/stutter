use super::{
    ObjectiveComparisonInput, ObjectiveSignalQuality,
    overlap::{self, Overlap},
};
use crate::{autotune::comparison::ExperimentResult, diagnosis::IRQ_SIGNIFICANT_NS};

pub(super) fn compare(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    let (baseline, candidate) = (input.baseline_signals, input.candidate_signals);
    let overlap = Overlap {
        name: "IRQ",
        count: (
            baseline.irq_overlap_count.unwrap_or(0),
            candidate.irq_overlap_count.unwrap_or(0),
        ),
        worst_ns: (
            baseline.irq_worst_overlap_ns.unwrap_or(0),
            candidate.irq_worst_overlap_ns.unwrap_or(0),
        ),
        significant_ns: IRQ_SIGNIFICANT_NS,
        approximate: [baseline, candidate].iter().any(|signals| {
            signals.signal_quality.irq_overlap == ObjectiveSignalQuality::Approximate
        }),
    };
    overlap::compare(&input, generic_score_result, overlap)
}
