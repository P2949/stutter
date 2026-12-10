//! Candidate ranking and no-action explanation helpers; this module owns ordering, not proposal evaluation.

use crate::autotune::planning::{denial::grouped_denials, model::CandidateEvaluation};

pub(crate) fn no_action_reason_for_evaluations(evaluations: &[CandidateEvaluation]) -> String {
    if evaluations.is_empty() {
        return "no candidate providers produced an eligible candidate".to_owned();
    }

    let grouped = grouped_denials(evaluations);
    if grouped.is_empty() {
        return "candidate providers produced no eligible candidate".to_owned();
    }

    let reason_counts = grouped
        .iter()
        .take(4)
        .map(|summary| format!("{}={}", summary.reason_code, summary.count))
        .collect::<Vec<_>>()
        .join(",");
    let top_message = evaluations
        .iter()
        .find(|evaluation| !evaluation.eligible)
        .and_then(|evaluation| evaluation.deny_messages.first())
        .cloned()
        .unwrap_or_else(|| "all candidates were denied".to_owned());

    format!("{top_message}; deny_reason_counts={reason_counts}")
}

pub(crate) fn sort_candidate_evaluations(evaluations: &mut [CandidateEvaluation]) {
    evaluations.sort_by(|left, right| {
        (!left.eligible)
            .cmp(&(!right.eligible))
            .then_with(|| {
                left.rank
                    .unwrap_or(i64::MAX)
                    .cmp(&right.rank.unwrap_or(i64::MAX))
            })
            .then_with(|| right.confidence.total_cmp(&left.confidence))
            .then_with(|| left.candidate_name.cmp(&right.candidate_name))
    });
}

/// Lower ranks first. The result is signed so a credit on a low hint stays ahead of an equal hint
/// without one.
pub(crate) fn rank_with_workload_memory(rank_hint: u32, memory_adjustment: Option<i32>) -> i64 {
    i64::from(rank_hint) + i64::from(memory_adjustment.unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::rank_with_workload_memory;

    #[test]
    fn a_credit_on_the_lowest_hint_still_ranks_it_first() {
        assert!(rank_with_workload_memory(0, Some(-100)) < rank_with_workload_memory(0, None));
        assert!(rank_with_workload_memory(50, Some(-100)) < rank_with_workload_memory(0, None));
    }
}
