use super::{
    ObjectiveComparisonInput, ObjectiveSignals,
    relative_change::{RelativeChange, classify_relative_change},
};
use crate::autotune::{
    comparison::{ExperimentResult, regression_percent_f64},
    experiment::WindowScore,
};

pub(super) fn reject_invalid_or_low_quality(
    input: &ObjectiveComparisonInput<'_>,
    generic_score_result: &ExperimentResult,
) -> Option<ExperimentResult> {
    if matches!(generic_score_result, ExperimentResult::Invalid { .. })
        || input.target_disappeared
        || input.data_quality.is_low()
    {
        return Some(generic_score_result.clone());
    }

    None
}

pub(super) fn missing_objective_signals(
    input: &ObjectiveComparisonInput<'_>,
) -> Option<ExperimentResult> {
    let mut missing = input
        .baseline_signals
        .missing_required_signals_for(input.objective)
        .into_iter()
        .map(|signal| format!("baseline.{signal}"))
        .collect::<Vec<_>>();
    missing.extend(
        input
            .candidate_signals
            .missing_required_signals_for(input.objective)
            .into_iter()
            .map(|signal| format!("candidate.{signal}")),
    );

    (!missing.is_empty()).then(|| ExperimentResult::Inconclusive {
        reason: format!(
            "missing required objective signal(s) for {:?}: {}",
            input.objective,
            missing.join(", ")
        ),
    })
}

pub(super) fn reject_if_power_or_thermal_regressed(
    input: &ObjectiveComparisonInput<'_>,
) -> Option<ExperimentResult> {
    if let (Some(false), Some(true)) = (
        input.baseline_signals.thermal_degraded,
        input.candidate_signals.thermal_degraded,
    ) {
        return Some(objective_regressed(input));
    }

    if let (Some(baseline), Some(candidate)) = (
        input.baseline_signals.thermal_throttle_count,
        input.candidate_signals.thermal_throttle_count,
    ) && candidate > baseline
    {
        return Some(objective_regressed(input));
    }

    if let (Some(false), Some(true)) = (
        input.baseline_signals.cpu_power_limited,
        input.candidate_signals.cpu_power_limited,
    ) {
        return Some(objective_regressed(input));
    }

    if let (Some(false), Some(true)) = (
        input.baseline_signals.gpu_power_limited,
        input.candidate_signals.gpu_power_limited,
    ) {
        return Some(objective_regressed(input));
    }

    None
}

/// A candidate that reports thermal degradation, throttling or power limiting against a baseline that could not
/// say is not a favorable sentinel: the effect cannot be told apart from what was already happening.
pub(super) fn guard_signal_without_baseline(
    input: &ObjectiveComparisonInput<'_>,
) -> Option<&'static str> {
    let (baseline, candidate) = (input.baseline_signals, input.candidate_signals);
    if baseline.thermal_degraded.is_none() && candidate.thermal_degraded == Some(true) {
        Some("thermal degradation")
    } else if baseline.thermal_throttle_count.is_none()
        && candidate
            .thermal_throttle_count
            .is_some_and(|count| count > 0)
    {
        Some("thermal throttling")
    } else if baseline.cpu_power_limited.is_none() && candidate.cpu_power_limited == Some(true) {
        Some("CPU power limiting")
    } else if baseline.gpu_power_limited.is_none() && candidate.gpu_power_limited == Some(true) {
        Some("GPU power limiting")
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PrimaryMetricComparison {
    Improved,
    Regressed,
    Unchanged,
    Missing,
}

pub(super) fn frame_p99_comparison(
    input: &ObjectiveComparisonInput<'_>,
    regression_slack_ms: f64,
) -> PrimaryMetricComparison {
    if input
        .baseline_signals
        .signal_quality
        .frame_pacing
        .is_missing()
        || input
            .candidate_signals
            .signal_quality
            .frame_pacing
            .is_missing()
    {
        return PrimaryMetricComparison::Missing;
    }

    let observed = |value: Option<f64>| value.filter(|value| value.is_finite() && *value > 0.0);
    match (
        observed(input.baseline_signals.frame_p99_ms),
        observed(input.candidate_signals.frame_p99_ms),
    ) {
        (Some(baseline), Some(candidate)) if candidate > baseline + regression_slack_ms => {
            PrimaryMetricComparison::Regressed
        }
        (Some(baseline), Some(candidate)) if candidate < baseline => {
            PrimaryMetricComparison::Improved
        }
        (Some(_), Some(_)) => PrimaryMetricComparison::Unchanged,
        _ => PrimaryMetricComparison::Missing,
    }
}

/// Whether a count of events fell by more than two standard errors of the two counts.
pub(super) fn fell_beyond_noise((baseline, candidate): (u64, u64)) -> bool {
    baseline.saturating_sub(candidate) as f64
        > 2.0 * (baseline.saturating_add(candidate) as f64).sqrt()
}

pub(super) fn compare_interactivity_objective(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    let Some((baseline, candidate)) =
        foreground_over_5ms_per_sample(input.baseline_signals, input.baseline).zip(
            foreground_over_5ms_per_sample(input.candidate_signals, input.candidate),
        )
    else {
        return generic_score_result;
    };
    if significantly_higher(candidate, baseline) {
        return objective_regressed(&input);
    }
    if baseline.0 >= MINIMUM_PRIMARY_COUNT && significantly_higher(baseline, candidate) {
        return improved_with_generic_guard(generic_score_result, rate(baseline), rate(candidate));
    }
    // Late events that did not fall by more than their noise earn nothing, whatever the score says, and an unchanged
    // rate is no fall at all.
    match generic_score_result {
        ExperimentResult::Improved { .. } => ExperimentResult::Inconclusive {
            reason: format!(
                "foreground late events went from {} in {} samples to {} in {}, within their noise",
                baseline.0, baseline.1, candidate.0, candidate.1
            ),
        },
        other => other,
    }
}

/// The foreground veto of another objective's keep: its over-5-ms rate must be worse by more than the counts' own noise,
/// so one more event in a long window reverts nothing.
pub(super) fn foreground_guard_regressed(input: &ObjectiveComparisonInput<'_>) -> bool {
    foreground_over_5ms_per_sample(input.candidate_signals, input.candidate)
        .zip(foreground_over_5ms_per_sample(
            input.baseline_signals,
            input.baseline,
        ))
        .is_some_and(|(candidate, baseline)| significantly_higher(candidate, baseline))
}

pub(super) fn foreground_over_5ms_comparison(
    input: &ObjectiveComparisonInput<'_>,
) -> PrimaryMetricComparison {
    match (
        foreground_over_5ms_per_sample(input.baseline_signals, input.baseline),
        foreground_over_5ms_per_sample(input.candidate_signals, input.candidate),
    ) {
        (Some(baseline), Some(candidate)) if rate(candidate) > rate(baseline) => {
            PrimaryMetricComparison::Regressed
        }
        (Some(baseline), Some(candidate)) if rate(candidate) < rate(baseline) => {
            PrimaryMetricComparison::Improved
        }
        (Some(_), Some(_)) => PrimaryMetricComparison::Unchanged,
        _ => PrimaryMetricComparison::Missing,
    }
}

fn rate((events, samples): (u64, u64)) -> f64 {
    events as f64 / samples as f64
}

/// How many pooled standard errors two rates must differ by before one window's tail is called worse.
const RATE_MARGIN_STANDARD_ERRORS: f64 = 2.0;

/// Whether the rate `events/samples` of `higher` exceeds that of `lower` by more than their counts' own uncertainty.
pub(super) fn significantly_higher(higher: (u64, u64), lower: (u64, u64)) -> bool {
    if higher.1 == 0 || lower.1 == 0 {
        return false;
    }
    let (high_n, low_n) = (higher.1 as f64, lower.1 as f64);
    let pooled = (higher.0 as f64 + lower.0 as f64) / (high_n + low_n);
    let error = (pooled * (1.0 - pooled).max(0.0) * (1.0 / high_n + 1.0 / low_n)).sqrt();
    higher.0 as f64 / high_n - lower.0 as f64 / low_n > RATE_MARGIN_STANDARD_ERRORS * error
}

fn foreground_over_5ms_per_sample(
    signals: &ObjectiveSignals,
    score: &WindowScore,
) -> Option<(u64, u64)> {
    if signals.signal_quality.foreground_latency.is_missing() {
        return None;
    }

    let over_5ms = signals.foreground_over_5ms?;
    let scored_samples = score.scored_samples;
    (scored_samples > 0).then_some((over_5ms, scored_samples))
}

pub(super) fn reject_if_frame_pacing_regressed(
    input: &ObjectiveComparisonInput<'_>,
) -> Option<ExperimentResult> {
    if frame_p99_comparison(input, 1.0) == PrimaryMetricComparison::Regressed {
        return Some(objective_regressed(input));
    }

    reject_if_foreground_regressed(input)
}

pub(super) fn reject_if_foreground_regressed(
    input: &ObjectiveComparisonInput<'_>,
) -> Option<ExperimentResult> {
    if score_frame_p99_regressed(input, 2.0) || foreground_guard_regressed(input) {
        return Some(objective_regressed(input));
    }

    None
}

/// Whatever the objective, a candidate that stopped producing the frames its baseline had is not an improvement: no
/// frame veto could judge it. A regression found by other evidence stands.
pub(super) fn no_improvement_without_frames(
    input: &ObjectiveComparisonInput<'_>,
    result: ExperimentResult,
) -> ExperimentResult {
    let lost = input.baseline.score.frame_p99_ms > 0.0 && input.candidate.score.frame_p99_ms <= 0.0;
    if lost && matches!(result, ExperimentResult::Improved { .. }) {
        return ExperimentResult::Inconclusive {
            reason: "the candidate window has no frames to compare with the baseline's".to_owned(),
        };
    }
    result
}

/// A score's frame p99 of zero means no frame was seen, never a zero frame time.
pub(super) fn score_frame_p99_regressed(
    input: &ObjectiveComparisonInput<'_>,
    slack_ms: f64,
) -> bool {
    let (baseline, candidate) = (
        input.baseline.score.frame_p99_ms,
        input.candidate.score.frame_p99_ms,
    );
    baseline > 0.0 && candidate > baseline + slack_ms
}

/// The smallest relative drop of a primary count, rate or duration that is read as more than noise.
pub(super) const MINIMUM_PRIMARY_CHANGE_PERCENT: f64 = 12.5;

/// The fewest baseline events a counted primary signal is judged on: one or two fewer of one or two is chance.
pub(super) const MINIMUM_PRIMARY_COUNT: u64 = 3;

/// [`improved_with_generic_guard`] for a count, which a relative change alone would call a whole improvement when a
/// single event did not recur.
pub(super) fn improved_count_with_generic_guard(
    generic_score_result: ExperimentResult,
    baseline: u64,
    candidate: u64,
) -> ExperimentResult {
    let judged =
        improved_with_generic_guard(generic_score_result, baseline as f64, candidate as f64);
    if baseline < MINIMUM_PRIMARY_COUNT && matches!(judged, ExperimentResult::Improved { .. }) {
        return ExperimentResult::Inconclusive {
            reason: format!(
                "primary count {baseline} is below the {MINIMUM_PRIMARY_COUNT} events needed to judge a change"
            ),
        };
    }
    judged
}

/// A primary improvement is its own relative change, `baseline` to `candidate` with lower better; the generic score
/// can only veto it. A smaller change stays inconclusive.
pub(super) fn improved_with_generic_guard(
    generic_score_result: ExperimentResult,
    baseline: f64,
    candidate: f64,
) -> ExperimentResult {
    improved_beyond_with_generic_guard(
        generic_score_result,
        baseline,
        candidate,
        MINIMUM_PRIMARY_CHANGE_PERCENT,
    )
}

/// [`improved_with_generic_guard`] with the noise floor of this signal.
pub(super) fn improved_beyond_with_generic_guard(
    generic_score_result: ExperimentResult,
    baseline: f64,
    candidate: f64,
    minimum_percent: f64,
) -> ExperimentResult {
    if matches!(
        generic_score_result,
        ExperimentResult::Regressed { .. } | ExperimentResult::Invalid { .. }
    ) {
        return generic_score_result;
    }
    match classify_relative_change(baseline, candidate, minimum_percent) {
        RelativeChange::Improved(improvement_percent) => ExperimentResult::Improved {
            improvement_percent,
        },
        RelativeChange::Regressed(change) | RelativeChange::Inconclusive(change) => {
            ExperimentResult::Inconclusive {
                reason: format!(
                    "primary signal changed {change:.2}%, short of the {minimum_percent}% needed"
                ),
            }
        }
    }
}

pub(super) fn objective_regressed(input: &ObjectiveComparisonInput<'_>) -> ExperimentResult {
    ExperimentResult::Regressed {
        regression_percent: objective_regression_percent(input.baseline, input.candidate),
    }
}

pub(super) fn objective_regression_percent(baseline: &WindowScore, candidate: &WindowScore) -> f64 {
    match (baseline.score_per_sample(), candidate.score_per_sample()) {
        (Some(baseline), Some(candidate)) => regression_percent_f64(baseline, candidate),
        _ => 0.0,
    }
}

#[cfg(test)]
mod primary_change_tests {
    use super::*;

    #[test]
    fn a_small_primary_change_is_not_an_improvement_and_a_real_one_reports_its_size() {
        let generic = || ExperimentResult::Inconclusive {
            reason: "generic".into(),
        };
        for (baseline, candidate) in [(100.0, 99.0), (10.0, 9.0), (0.0, 0.0)] {
            assert!(matches!(
                improved_with_generic_guard(generic(), baseline, candidate),
                ExperimentResult::Inconclusive { .. }
            ));
        }
        assert_eq!(
            improved_with_generic_guard(generic(), 10.0, 5.0),
            ExperimentResult::Improved {
                improvement_percent: 50.0
            }
        );
        let veto = ExperimentResult::Regressed {
            regression_percent: 20.0,
        };
        assert_eq!(improved_with_generic_guard(veto.clone(), 10.0, 5.0), veto);
    }
}
