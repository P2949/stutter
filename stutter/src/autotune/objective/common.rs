use super::{ObjectiveComparisonInput, ObjectiveSignals};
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

pub(super) fn compare_interactivity_objective(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    match foreground_over_5ms_comparison(&input) {
        PrimaryMetricComparison::Improved => improved_with_generic_guard(generic_score_result),
        PrimaryMetricComparison::Regressed => objective_regressed(&input),
        PrimaryMetricComparison::Unchanged | PrimaryMetricComparison::Missing => {
            generic_score_result
        }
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

pub(super) fn improved_with_generic_guard(
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    match generic_score_result {
        ExperimentResult::Regressed { .. } | ExperimentResult::Invalid { .. } => {
            generic_score_result
        }
        ExperimentResult::Improved {
            improvement_percent,
        } => ExperimentResult::Improved {
            improvement_percent,
        },
        ExperimentResult::Inconclusive { .. } => ExperimentResult::Improved {
            improvement_percent: 0.0,
        },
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
