use std::collections::BTreeMap;

use super::{RankingConfidence, TuneCandidateSummary, TuneProfileStats};

pub(super) fn select_best_profile(grouped: &BTreeMap<String, Vec<TuneCandidateSummary>>) -> String {
    grouped
        .iter()
        .filter(|(_, runs)| runs.iter().any(|r| r.valid))
        .min_by_key(|(_, runs)| aggregate_profile_rank(runs))
        .map(|(name, _)| name.clone())
        .unwrap_or_default()
}

pub fn aggregate_profile_rank(runs: &[TuneCandidateSummary]) -> impl Ord {
    let invalid_run_count = runs.iter().filter(|r| !r.valid).count();
    let valid_runs: Vec<&TuneCandidateSummary> = runs.iter().filter(|r| r.valid).collect();

    let score_totals: Vec<u64> = valid_runs
        .iter()
        .map(|r| r.diagnostic_raw_score_total)
        .collect();
    let over_5ms: Vec<u64> = valid_runs.iter().map(|r| r.over_5ms).collect();
    let over_2ms: Vec<u64> = valid_runs.iter().map(|r| r.over_2ms).collect();
    let over_1ms: Vec<u64> = valid_runs.iter().map(|r| r.over_1ms).collect();
    let frame_over_50ms: Vec<u64> = valid_runs
        .iter()
        .map(|r| over_rate_ppm(r.frame_over_50ms, r.frame_count))
        .collect();
    let frame_over_33ms: Vec<u64> = valid_runs
        .iter()
        .map(|r| over_rate_ppm(r.frame_over_33ms, r.frame_count))
        .collect();
    let frame_over_16ms: Vec<u64> = valid_runs
        .iter()
        .map(|r| over_rate_ppm(r.frame_over_16ms, r.frame_count))
        .collect();
    // A run without frames has no tail: it ranks behind every measured one, never as a tail of zero.
    let measured = |ms: f64| {
        if ms > 0.0 {
            (ms * 1000.0) as u64
        } else {
            u64::MAX
        }
    };
    let frame_p99s: Vec<u64> = valid_runs
        .iter()
        .map(|r| measured(r.frame_p99_ms))
        .collect();
    let frame_maxes: Vec<u64> = valid_runs
        .iter()
        .map(|r| measured(r.frame_max_ms))
        .collect();
    let max_latencies: Vec<u64> = valid_runs.iter().map(|r| r.max_latency_ns).collect();

    (
        // A profile with no valid run has medians of zero that mean nothing: it ranks behind every profile with one.
        (valid_runs.is_empty(), invalid_run_count),
        median_u64(score_totals.clone()),
        median_u64(over_5ms),
        median_u64(over_2ms),
        median_u64(over_1ms),
        median_u64(frame_over_50ms),
        median_u64(frame_over_33ms),
        median_u64(frame_over_16ms),
        worst_u64(score_totals),
        worst_u64(frame_p99s),
        worst_u64(frame_maxes),
        worst_u64(max_latencies),
    )
}

/// `None` when there are no values: no samples is not a measurement of zero.
pub fn percentile_nearest_rank_u64(values: &mut [u64], percentile: f64) -> Option<u64> {
    if values.is_empty() {
        return None;
    }

    values.sort_unstable();
    let percentile = percentile.clamp(0.0, 100.0);
    Some(values[crate::nearest_rank::index(values.len(), percentile / 100.0)])
}

pub fn iqr_u64(values: Vec<u64>) -> Option<u64> {
    let mut q25_values = values.clone();
    let q25 = percentile_nearest_rank_u64(&mut q25_values, 25.0)?;
    let mut q75_values = values;
    let q75 = percentile_nearest_rank_u64(&mut q75_values, 75.0)?;
    Some(q75.saturating_sub(q25))
}

pub fn mean_u64(values: &[u64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }

    values.iter().map(|value| *value as f64).sum::<f64>() / values.len() as f64
}

pub fn sample_stddev_u64(values: &[u64]) -> f64 {
    if values.len() < 2 {
        return 0.0;
    }

    let mean = mean_u64(values);
    let variance = values
        .iter()
        .map(|value| {
            let diff = *value as f64 - mean;
            diff * diff
        })
        .sum::<f64>()
        / (values.len() as f64 - 1.0);

    variance.sqrt()
}

fn pooled_stddev(left: f64, left_n: usize, right: f64, right_n: usize) -> f64 {
    if left_n < 2 || right_n < 2 {
        return 0.0;
    }

    let numerator = ((left_n - 1) as f64 * left * left) + ((right_n - 1) as f64 * right * right);
    let denominator = (left_n + right_n - 2) as f64;

    if denominator <= 0.0 {
        0.0
    } else {
        (numerator / denominator).sqrt()
    }
}

pub(super) fn normalized_effect_size(delta_abs: i64, pooled_stddev: f64) -> Option<f64> {
    if pooled_stddev <= f64::EPSILON {
        return None;
    }

    Some(delta_abs.unsigned_abs() as f64 / pooled_stddev)
}

pub(super) fn noise_ratio(iqr: u64, median: u64) -> Option<f64> {
    (median > 0).then_some(iqr as f64 / median as f64)
}

pub fn profile_stats_from_grouped(
    grouped: &BTreeMap<String, Vec<TuneCandidateSummary>>,
) -> Vec<TuneProfileStats> {
    grouped
        .iter()
        .map(|(profile, runs)| {
            let valid_runs = runs.iter().filter(|run| run.valid).collect::<Vec<_>>();
            let score_totals = valid_runs
                .iter()
                .map(|run| run.diagnostic_raw_score_total)
                .collect::<Vec<_>>();
            let over_5ms = valid_runs
                .iter()
                .map(|run| run.over_5ms)
                .collect::<Vec<_>>();
            let frame_p99_us = valid_runs
                .iter()
                .filter(|run| run.frame_p99_ms > 0.0)
                .map(|run| (run.frame_p99_ms * 1000.0) as u64)
                .collect::<Vec<_>>();

            // Zero where there is nothing to summarize; `valid_runs` beside it says so.
            let score_median = median_u64(score_totals.clone()).unwrap_or(0);
            let score_iqr = iqr_u64(score_totals.clone()).unwrap_or(0);
            let over_5ms_median = median_u64(over_5ms.clone()).unwrap_or(0);
            let over_5ms_iqr = iqr_u64(over_5ms.clone()).unwrap_or(0);
            let frame_p99_median = median_u64(frame_p99_us.clone()).unwrap_or(0);
            let frame_p99_iqr = iqr_u64(frame_p99_us.clone()).unwrap_or(0);

            TuneProfileStats {
                profile: profile.clone(),
                valid_runs: valid_runs.len(),
                invalid_runs: runs.len().saturating_sub(valid_runs.len()),
                median_diagnostic_raw_score_total: score_median,
                iqr_diagnostic_raw_score_total: score_iqr,
                worst_diagnostic_raw_score_total: worst_u64(score_totals.clone()),
                mean_diagnostic_raw_score_total: mean_u64(&score_totals),
                stddev_diagnostic_raw_score_total: sample_stddev_u64(&score_totals),
                median_over_5ms: over_5ms_median,
                iqr_over_5ms: over_5ms_iqr,
                mean_over_5ms: mean_u64(&over_5ms),
                stddev_over_5ms: sample_stddev_u64(&over_5ms),
                median_frame_p99_us: frame_p99_median,
                iqr_frame_p99_us: frame_p99_iqr,
                mean_frame_p99_us: mean_u64(&frame_p99_us),
                stddev_frame_p99_us: sample_stddev_u64(&frame_p99_us),
            }
        })
        .collect()
}

pub fn assess_ranking_confidence(
    profile_stats: &[TuneProfileStats],
    _grouped: &BTreeMap<String, Vec<TuneCandidateSummary>>,
    best_profile: &str,
    runs: u32,
) -> (RankingConfidence, Vec<String>) {
    let mut notes = Vec::new();
    let mut valid_stats = profile_stats
        .iter()
        .filter(|stat| stat.valid_runs > 0)
        .collect::<Vec<_>>();
    valid_stats.sort_by_key(|stat| stat.median_diagnostic_raw_score_total);

    if valid_stats.len() < 2 {
        notes.push("fewer than two profiles produced valid runs".to_owned());
        return (RankingConfidence::Unstable, notes);
    }

    let Some(best) = valid_stats
        .iter()
        .copied()
        .find(|stat| stat.profile == best_profile)
    else {
        notes.push("best profile did not produce valid runs".to_owned());
        return (RankingConfidence::Unstable, notes);
    };

    if runs >= 3 && best.valid_runs < 2 {
        notes.push("best profile has fewer than two valid runs".to_owned());
        return (RankingConfidence::Unstable, notes);
    }

    let Some(second) = valid_stats
        .iter()
        .copied()
        .find(|stat| stat.profile != best.profile)
    else {
        notes.push("no second valid profile is available for comparison".to_owned());
        return (RankingConfidence::Unstable, notes);
    };

    let diff = second
        .median_diagnostic_raw_score_total
        .abs_diff(best.median_diagnostic_raw_score_total);
    let score_stddev = pooled_stddev(
        best.stddev_diagnostic_raw_score_total,
        best.valid_runs,
        second.stddev_diagnostic_raw_score_total,
        second.valid_runs,
    );
    let score_effect_size =
        normalized_effect_size(i64::try_from(diff).unwrap_or(i64::MAX), score_stddev);
    if let Some(effect) = score_effect_size
        && effect < 0.50
    {
        notes.push(format!(
            "best and second-best median scores have small normalized effect size ({:.2}σ)",
            effect
        ));
        return (RankingConfidence::Unstable, notes);
    }

    let max_iqr = best
        .iqr_diagnostic_raw_score_total
        .max(second.iqr_diagnostic_raw_score_total);
    if diff <= max_iqr && max_iqr > 0 {
        notes.push(format!(
            "best and second-best median scores are close relative to variance (diff={diff}, max_iqr={max_iqr})"
        ));
        return (RankingConfidence::Unstable, notes);
    }

    let five_percent_second = second.median_diagnostic_raw_score_total / 20;
    let close_to_second = diff <= five_percent_second;

    if runs < 3 {
        notes.push("--runs is less than 3; ranking confidence is limited".to_owned());
    }
    if best.invalid_runs > 0 {
        notes.push("best profile has invalid runs".to_owned());
    }
    if close_to_second {
        notes.push(format!(
            "best median score is within 5% of second-best (diff={diff})"
        ));
    }
    if best.iqr_diagnostic_raw_score_total > 0 {
        notes.push("best profile score IQR is non-zero".to_owned());
    }

    if runs < 3 || best.invalid_runs > 0 || close_to_second {
        (RankingConfidence::Low, notes)
    } else if best.iqr_diagnostic_raw_score_total > 0
        || second.iqr_diagnostic_raw_score_total > 0
        || !notes.is_empty()
    {
        (RankingConfidence::Medium, notes)
    } else {
        (RankingConfidence::High, notes)
    }
}

pub fn median_u64(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

pub fn worst_u64(values: Vec<u64>) -> u64 {
    values.into_iter().max().unwrap_or(0)
}

/// Frames over a threshold per million frames, so a profile that renders more frames in the same time is not ranked worse
/// for it. A run that recorded no frames has shown nothing and ranks as the worst, never as free of slow frames.
fn over_rate_ppm(over: u64, frames: usize) -> u64 {
    over.saturating_mul(1_000_000)
        .checked_div(frames as u64)
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod rate_tests {
    use super::over_rate_ppm;

    #[test]
    fn ranking_compares_slow_frames_by_rate_not_by_how_many_frames_ran() {
        assert_eq!(over_rate_ppm(10, 1_000), over_rate_ppm(20, 2_000));
        assert!(over_rate_ppm(10, 2_000) < over_rate_ppm(10, 1_000));
        assert_eq!(over_rate_ppm(0, 1_000), 0);
        assert_eq!(over_rate_ppm(0, 0), u64::MAX);
        assert_eq!(over_rate_ppm(3, 0), u64::MAX);
    }
}

#[cfg(test)]
mod frameless_tests {
    use super::*;

    #[test]
    fn a_run_without_frames_does_not_rank_as_a_tail_of_zero() {
        let run = |p99: f64| -> TuneCandidateSummary {
            serde_json::from_value(serde_json::json!({
                "profile": "p", "iteration": 1, "run_dir": "/tmp/r", "applied_tasks": 1,
                "profile_plan": null, "warmup_seconds": 0, "measure_seconds": 1,
                "interval_count": 1, "samples": 100, "scored_samples": 100,
                "diagnostic_raw_score_total": 1, "over_1ms": 0, "over_2ms": 0, "over_5ms": 0,
                "max_latency_ns": 0, "frame_count": 0, "frame_max_ms": p99, "frame_p99_ms": p99,
                "frame_over_16ms": 0, "frame_over_33ms": 0, "frame_over_50ms": 0,
                "coverage": crate::tune::TuneCoverageMetrics::default(), "valid": true,
            }))
            .unwrap()
        };
        let (framed, frameless) = ([run(20.0)], [run(0.0)]);
        assert!(aggregate_profile_rank(&framed) < aggregate_profile_rank(&frameless));
        let invalid = || TuneCandidateSummary {
            valid: false,
            ..run(20.0)
        };
        let (never_valid, mostly_valid) = ([invalid()], [invalid(), invalid(), run(20.0)]);
        assert!(aggregate_profile_rank(&mostly_valid) < aggregate_profile_rank(&never_valid));
    }
}
