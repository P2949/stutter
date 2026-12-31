//! The rule both overlap objectives share: a count of events at or above a significance floor, then the worst case.
//!
//! The floors come from ten identical 30 s recordings of a synthetic CPU and disk load on one idle host, not from
//! a game. In the steady half of them the count of block I/O events over its floor stayed within 4% while the worst
//! latency rose by up to 24% from one window to the next, and every interrupt handler stayed under its floor.
//!
//! They are provisional. The recordings they were chosen from are the ones they were compared with, later windows of
//! the same runs varied more, and nothing held out has judged them: they are not validated evidence of anything.

use super::{
    ObjectiveComparisonInput,
    common::{
        MINIMUM_PRIMARY_CHANGE_PERCENT, MINIMUM_PRIMARY_COUNT, fell_beyond_noise,
        improved_beyond_with_generic_guard, improved_count_with_generic_guard, objective_regressed,
    },
    relative_change::{RelativeChange, classify_relative_change},
};
use crate::autotune::comparison::ExperimentResult;

/// The smallest relative change of a worst case, in either direction, that is read as more than noise.
pub(super) const MINIMUM_WORST_CHANGE_PERCENT: f64 = 25.0;

pub(super) struct Overlap {
    pub(super) name: &'static str,
    /// Baseline then candidate.
    pub(super) count: (u64, u64),
    pub(super) worst_ns: (u64, u64),
    /// A worst case below this is not an overlap, so its movement says nothing.
    pub(super) significant_ns: u64,
    pub(super) approximate: bool,
}

/// From nothing, any event is a rise: there is no noise to measure it against.
fn rose((baseline, candidate): (u64, u64), percent: f64) -> bool {
    candidate > baseline
        && (baseline == 0
            || matches!(
                classify_relative_change(baseline as f64, candidate as f64, percent),
                RelativeChange::Regressed(_)
            ))
}

pub(super) fn compare(
    input: &ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
    overlap: Overlap,
) -> ExperimentResult {
    let (baseline_count, candidate_count) = overlap.count;
    let (baseline_worst, candidate_worst) = overlap.worst_ns;
    let worst_significantly_rose = candidate_worst >= overlap.significant_ns
        && rose(overlap.worst_ns, MINIMUM_WORST_CHANGE_PERCENT);

    if rose(overlap.count, MINIMUM_PRIMARY_CHANGE_PERCENT) || worst_significantly_rose {
        return objective_regressed(input);
    }

    // A score that says harm stands, whatever keeps the overlap from earning anything.
    if matches!(
        generic_score_result,
        ExperimentResult::Regressed { .. } | ExperimentResult::Invalid { .. }
    ) {
        return generic_score_result;
    }

    let inconclusive = |what: &str| ExperimentResult::Inconclusive {
        reason: format!("{} {what}", overlap.name),
    };
    // An attribution that was only approximated can count against a candidate, never for it.
    if overlap.approximate {
        return inconclusive("overlap attribution is approximate");
    }

    // The count is the primary; the worst case decides only when the counts are equal.
    if candidate_count < baseline_count {
        // A rise too small to call a regression still earns the candidate nothing.
        if candidate_worst > baseline_worst && candidate_worst >= overlap.significant_ns {
            return inconclusive("count fell while the worst case rose");
        }
        if !fell_beyond_noise(overlap.count) {
            return inconclusive("count fell within its noise");
        }
        return improved_count_with_generic_guard(
            generic_score_result,
            baseline_count,
            candidate_count,
        );
    }
    // One or two events have no worst case worth reading.
    if candidate_count == baseline_count
        && baseline_count >= MINIMUM_PRIMARY_COUNT
        && baseline_worst >= overlap.significant_ns
        && candidate_worst < baseline_worst
    {
        return improved_beyond_with_generic_guard(
            generic_score_result,
            baseline_worst as f64,
            candidate_worst as f64,
            MINIMUM_WORST_CHANGE_PERCENT,
        );
    }

    inconclusive("objective primary signal did not improve")
}
