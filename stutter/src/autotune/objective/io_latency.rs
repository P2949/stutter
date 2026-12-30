use super::{
    ObjectiveComparisonInput, ObjectiveSignalQuality,
    overlap::{self, Overlap},
};
use crate::{autotune::comparison::ExperimentResult, diagnosis::BLOCK_IO_SIGNIFICANT_NS};

pub(super) fn compare(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    let (baseline, candidate) = (input.baseline_signals, input.candidate_signals);
    let overlap = Overlap {
        name: "block I/O",
        count: (
            baseline.block_io_overlap_count.unwrap_or(0),
            candidate.block_io_overlap_count.unwrap_or(0),
        ),
        worst_ns: (
            baseline.block_io_worst_latency_ns.unwrap_or(0),
            candidate.block_io_worst_latency_ns.unwrap_or(0),
        ),
        significant_ns: BLOCK_IO_SIGNIFICANT_NS,
        approximate: [baseline, candidate].iter().any(|signals| {
            signals.signal_quality.block_io_overlap == ObjectiveSignalQuality::Approximate
        }),
    };
    overlap::compare(&input, generic_score_result, overlap)
}
