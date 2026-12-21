use super::{
    TuneSummary,
    statistics::{self, FormalMetricComparison},
};

pub(super) fn formal_metrics_between_profiles(
    summary: &TuneSummary,
    best_profile: &str,
    other_profile: &str,
) -> Vec<FormalMetricComparison> {
    let best_runs = summary
        .candidates
        .iter()
        .filter(|candidate| candidate.profile == best_profile && candidate.valid)
        .collect::<Vec<_>>();
    let other_runs = summary
        .candidates
        .iter()
        .filter(|candidate| candidate.profile == other_profile && candidate.valid)
        .collect::<Vec<_>>();

    vec![
        statistics::compare_lower_is_better_metric(
            "diagnostic_raw_score_total",
            "score_points",
            &other_runs
                .iter()
                .map(|run| run.diagnostic_raw_score_total as f64)
                .collect::<Vec<_>>(),
            &best_runs
                .iter()
                .map(|run| run.diagnostic_raw_score_total as f64)
                .collect::<Vec<_>>(),
        ),
        statistics::compare_lower_is_better_metric(
            "over_5ms",
            "samples",
            &other_runs
                .iter()
                .map(|run| run.over_5ms as f64)
                .collect::<Vec<_>>(),
            &best_runs
                .iter()
                .map(|run| run.over_5ms as f64)
                .collect::<Vec<_>>(),
        ),
        statistics::compare_lower_is_better_metric(
            "frame_p99_ms",
            "ms",
            &other_runs
                .iter()
                .map(|run| run.frame_p99_ms)
                .filter(|value| *value > 0.0)
                .collect::<Vec<_>>(),
            &best_runs
                .iter()
                .map(|run| run.frame_p99_ms)
                .filter(|value| *value > 0.0)
                .collect::<Vec<_>>(),
        ),
        statistics::compare_lower_is_better_metric(
            "frame_over_16ms",
            "per_1000_frames",
            &frame_rates(&other_runs, |run| run.frame_over_16ms),
            &frame_rates(&best_runs, |run| run.frame_over_16ms),
        ),
        statistics::compare_lower_is_better_metric(
            "frame_over_33ms",
            "per_1000_frames",
            &frame_rates(&other_runs, |run| run.frame_over_33ms),
            &frame_rates(&best_runs, |run| run.frame_over_33ms),
        ),
        statistics::compare_lower_is_better_metric(
            "frame_over_50ms",
            "per_1000_frames",
            &frame_rates(&other_runs, |run| run.frame_over_50ms),
            &frame_rates(&best_runs, |run| run.frame_over_50ms),
        ),
        statistics::compare_lower_is_better_metric(
            "max_latency_ns",
            "ns",
            &other_runs
                .iter()
                .map(|run| run.max_latency_ns as f64)
                .collect::<Vec<_>>(),
            &best_runs
                .iter()
                .map(|run| run.max_latency_ns as f64)
                .collect::<Vec<_>>(),
        ),
    ]
}

pub(super) fn extend_formal_metric_warnings(
    warnings: &mut Vec<String>,
    metrics: &[FormalMetricComparison],
) {
    for metric in metrics {
        for warning in &metric.uncertainty_warnings {
            push_unique(
                warnings,
                format!("{}: {}", metric.metric, neutral_side_labels(warning)),
            );
        }
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.iter().any(|existing| existing == &value) {
        values.push(value);
    }
}

pub(super) fn extend_formal_metric_why(why: &mut Vec<String>, metrics: &[FormalMetricComparison]) {
    for metric in metrics {
        let ci = metric
            .bootstrap_ci95
            .as_ref()
            .map(|ci| format!("95% CI [{:.3}, {:.3}]", ci.lower, ci.upper))
            .unwrap_or_else(|| "95% CI n/a".to_owned());
        why.push(format!(
            "formal A/B {}: comparison_median={:.3} selected_median={:.3} selected_improvement={:.3} effect_size={} {} enough_samples={} significant={} power={}",
            metric.metric,
            metric.baseline_median,
            metric.tuned_median,
            metric.improvement_delta,
            format_optional_float(metric.effect_size, 2),
            ci,
            metric.enough_samples,
            metric.statistically_significant,
            metric
                .power_estimate
                .as_ref()
                .and_then(|estimate| estimate.estimated_runs_per_side)
                .map(|runs| format!("{runs} runs/side"))
                .unwrap_or_else(|| "n/a".to_owned())
        ));
    }
}

fn format_optional_float(value: Option<f64>, digits: usize) -> String {
    value
        .map(|value| format!("{value:.digits$}"))
        .unwrap_or_else(|| "n/a".to_owned())
}

fn neutral_side_labels(value: &str) -> String {
    value
        .replace("baseline_runs", "comparison_runs")
        .replace("tuned_runs", "selected_runs")
        .replace("baseline distribution", "comparison distribution")
        .replace("tuned distribution", "selected distribution")
        .replace("baseline median", "comparison median")
        .replace("tuned median", "selected median")
        .replace("baseline_median", "comparison_median")
        .replace("tuned_median", "selected_median")
        .replace("baseline=", "comparison=")
        .replace("tuned=", "selected=")
}

/// Frames over a threshold per thousand frames, one value per run. Runs of different length are compared by rate, never
/// by raw count; a run with no frames has no rate and is left out rather than read as zero.
fn frame_rates(
    runs: &[&super::TuneCandidateSummary],
    over: impl Fn(&super::TuneCandidateSummary) -> u64,
) -> Vec<f64> {
    runs.iter()
        .filter(|run| run.frame_count > 0)
        .map(|run| over(run) as f64 * 1000.0 / run.frame_count as f64)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::tune::{TuneCandidateSummary, TuneCoverageMetrics};

    fn run(frames: usize, over_16: u64) -> TuneCandidateSummary {
        TuneCandidateSummary {
            profile: "p".to_owned(),
            iteration: 1,
            run_dir: PathBuf::from("/tmp/p-1"),
            applied_tasks: 1,
            profile_plan: None,
            warmup_seconds: 1,
            measure_seconds: 1,
            interval_count: 2,
            samples: 100,
            scored_samples: 100,
            diagnostic_raw_score_total: 0,
            over_1ms: 0,
            over_2ms: 0,
            over_5ms: 0,
            max_latency_ns: 0,
            frame_count: frames,
            frame_max_ms: 0.0,
            frame_p99_ms: 0.0,
            frame_over_16ms: over_16,
            frame_over_33ms: 0,
            frame_over_50ms: 0,
            coverage: TuneCoverageMetrics::default(),
            valid: true,
        }
    }

    #[test]
    fn frame_threshold_counts_are_compared_as_rates_and_a_frameless_run_has_none() {
        // Twice the frames and twice the slow frames is the same rate, not twice the harm.
        let short = run(1_000, 10);
        let long = run(2_000, 20);
        let empty = run(0, 0);
        let rates = frame_rates(&[&short, &long, &empty], |run| run.frame_over_16ms);
        assert_eq!(rates, vec![10.0, 10.0]);
    }
}
