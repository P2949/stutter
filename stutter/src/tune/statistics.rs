use serde::{Deserialize, Serialize};

pub const DEFAULT_BOOTSTRAP_ITERATIONS: usize = 2_000;
pub const DEFAULT_CONFIDENCE_LEVEL: f64 = 0.95;
/// Below four runs a side no two-sided comparison can reach 5% significance: with three a side the
/// most extreme of the 20 possible assignments still has probability 2/20.
pub const MIN_FORMAL_SAMPLES_PER_SIDE: usize = 4;
pub const RECOMMENDED_FORMAL_SAMPLES_PER_SIDE: usize = 5;
pub const HIGH_NOISE_RATIO: f64 = 0.25;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BootstrapConfidenceInterval {
    pub confidence_level: f64,
    pub lower: f64,
    pub upper: f64,
    pub iterations: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerEstimate {
    pub target_relative_improvement_percent: f64,
    pub estimated_runs_per_side: Option<usize>,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormalMetricComparison {
    pub metric: String,
    pub unit: String,
    pub lower_is_better: bool,

    pub baseline_samples: usize,
    pub tuned_samples: usize,

    #[serde(default)]
    pub baseline_values: Vec<f64>,
    #[serde(default)]
    pub tuned_values: Vec<f64>,

    pub baseline_median: f64,
    pub tuned_median: f64,

    #[serde(default)]
    pub baseline_iqr: f64,
    #[serde(default)]
    pub tuned_iqr: f64,

    #[serde(default)]
    pub baseline_noise_ratio: Option<f64>,
    #[serde(default)]
    pub tuned_noise_ratio: Option<f64>,

    /// Positive values mean the tuned/profile-under-test side improved over the
    /// baseline/comparison side for lower-is-better metrics.
    pub improvement_delta: f64,

    pub effect_size: Option<f64>,
    pub bootstrap_ci95: Option<BootstrapConfidenceInterval>,
    pub enough_samples: bool,
    pub not_enough_samples_reason: Option<String>,
    pub statistically_significant: bool,

    #[serde(default)]
    pub underpowered: bool,
    #[serde(default)]
    pub power_estimate: Option<PowerEstimate>,
    #[serde(default)]
    pub uncertainty_warnings: Vec<String>,
}

pub fn compare_lower_is_better_metric(
    metric: impl Into<String>,
    unit: impl Into<String>,
    baseline_values: &[f64],
    tuned_values: &[f64],
) -> FormalMetricComparison {
    let metric = metric.into();
    let unit = unit.into();

    let baseline_values = finite_values(baseline_values);
    let tuned_values = finite_values(tuned_values);

    // Zero where a side has no values; `enough_samples` then keeps the comparison from deciding anything.
    let baseline_median = median_f64(&baseline_values).unwrap_or(0.0);
    let tuned_median = median_f64(&tuned_values).unwrap_or(0.0);
    let baseline_iqr = iqr_f64(&baseline_values).unwrap_or(0.0);
    let tuned_iqr = iqr_f64(&tuned_values).unwrap_or(0.0);
    let baseline_noise_ratio = noise_ratio_f64(baseline_iqr, baseline_median);
    let tuned_noise_ratio = noise_ratio_f64(tuned_iqr, tuned_median);

    let improvement_delta = baseline_median - tuned_median;

    let enough_samples = baseline_values.len() >= MIN_FORMAL_SAMPLES_PER_SIDE
        && tuned_values.len() >= MIN_FORMAL_SAMPLES_PER_SIDE;

    let not_enough_samples_reason = if enough_samples {
        None
    } else {
        Some(format!(
            "not enough samples for formal A/B comparison: baseline_runs={} tuned_runs={} required_each={}",
            baseline_values.len(),
            tuned_values.len(),
            MIN_FORMAL_SAMPLES_PER_SIDE
        ))
    };

    let pooled_stddev = pooled_sample_stddev(&baseline_values, &tuned_values);
    let effect_size = if pooled_stddev > f64::EPSILON {
        Some(improvement_delta / pooled_stddev)
    } else {
        None
    };

    let bootstrap_ci95 = enough_samples.then(|| {
        bootstrap_median_delta_ci(
            &baseline_values,
            &tuned_values,
            DEFAULT_BOOTSTRAP_ITERATIONS,
            DEFAULT_CONFIDENCE_LEVEL,
            metric_seed(&metric, baseline_values.len(), tuned_values.len()),
        )
    });

    let interval_excludes_zero = bootstrap_ci95
        .as_ref()
        .is_some_and(|ci| ci.lower > 0.0 || ci.upper < 0.0);
    // A percentile bootstrap of medians is over-confident on a handful of runs, so where every split of the runs can
    // be counted the difference must also be rare among them.
    let statistically_significant = interval_excludes_zero
        && exact_permutation_p(&baseline_values, &tuned_values)
            .is_none_or(|p| p <= 1.0 - DEFAULT_CONFIDENCE_LEVEL);
    let power_estimate = Some(estimate_runs_per_side_for_effect(
        &baseline_values,
        &tuned_values,
        10.0,
    ));

    let mut uncertainty_warnings = Vec::new();

    if let Some(reason) = &not_enough_samples_reason {
        uncertainty_warnings.push(reason.clone());
    }

    if baseline_values.len() < RECOMMENDED_FORMAL_SAMPLES_PER_SIDE
        || tuned_values.len() < RECOMMENDED_FORMAL_SAMPLES_PER_SIDE
    {
        uncertainty_warnings.push(format!(
            "low sample count: baseline_runs={} tuned_runs={} recommended_each={}",
            baseline_values.len(),
            tuned_values.len(),
            RECOMMENDED_FORMAL_SAMPLES_PER_SIDE
        ));
    }

    if let Some(power_estimate) = &power_estimate
        && (baseline_values.len() < RECOMMENDED_FORMAL_SAMPLES_PER_SIDE
            || tuned_values.len() < RECOMMENDED_FORMAL_SAMPLES_PER_SIDE
            || enough_samples && !statistically_significant)
        && let Some(estimated) = power_estimate.estimated_runs_per_side
    {
        uncertainty_warnings.push(format!(
            "estimated {estimated} runs per side needed to detect {:.0}% improvement at current noise",
            power_estimate.target_relative_improvement_percent
        ));
    }

    if enough_samples && !statistically_significant {
        uncertainty_warnings.push(
            if interval_excludes_zero {
                "the difference is not rare among re-splits of the runs; A/B improvement is not statistically significant"
            } else {
                "bootstrap 95% CI crosses zero; A/B improvement is not statistically significant"
            }
            .to_owned(),
        );
    }

    if baseline_noise_ratio.is_some_and(|ratio| ratio >= HIGH_NOISE_RATIO) {
        uncertainty_warnings.push(format!(
            "baseline distribution is noisy: noise_ratio={:.2}",
            baseline_noise_ratio.unwrap_or_default()
        ));
    }

    if tuned_noise_ratio.is_some_and(|ratio| ratio >= HIGH_NOISE_RATIO) {
        uncertainty_warnings.push(format!(
            "tuned distribution is noisy: noise_ratio={:.2}",
            tuned_noise_ratio.unwrap_or_default()
        ));
    }

    let underpowered = !uncertainty_warnings.is_empty();

    FormalMetricComparison {
        metric,
        unit,
        lower_is_better: true,
        baseline_samples: baseline_values.len(),
        tuned_samples: tuned_values.len(),
        baseline_values,
        tuned_values,
        baseline_median,
        tuned_median,
        baseline_iqr,
        tuned_iqr,
        baseline_noise_ratio,
        tuned_noise_ratio,
        improvement_delta,
        effect_size,
        bootstrap_ci95,
        enough_samples,
        not_enough_samples_reason,
        statistically_significant,
        underpowered,
        power_estimate,
        uncertainty_warnings,
    }
}

pub fn estimate_runs_per_side_for_effect(
    baseline_values: &[f64],
    tuned_values: &[f64],
    target_relative_improvement_percent: f64,
) -> PowerEstimate {
    let baseline_values = finite_values(baseline_values);
    let tuned_values = finite_values(tuned_values);
    if baseline_values.len() < 2 || tuned_values.len() < 2 {
        return PowerEstimate {
            target_relative_improvement_percent,
            estimated_runs_per_side: None,
            reason: "sample-size estimate unavailable: at least two finite samples per side are required".to_owned(),
        };
    }

    let baseline_median = median_f64(&baseline_values).unwrap_or(0.0);
    if baseline_median.abs() <= f64::EPSILON {
        return PowerEstimate {
            target_relative_improvement_percent,
            estimated_runs_per_side: None,
            reason:
                "sample-size estimate unavailable: baseline median is zero or too close to zero"
                    .to_owned(),
        };
    }

    let pooled_stddev = pooled_sample_stddev(&baseline_values, &tuned_values);
    if pooled_stddev <= f64::EPSILON {
        return PowerEstimate {
            target_relative_improvement_percent,
            estimated_runs_per_side: None,
            reason: "sample-size estimate unavailable: current sample variance is zero or too low"
                .to_owned(),
        };
    }

    let target_absolute_delta =
        baseline_median.abs() * target_relative_improvement_percent.abs() / 100.0;
    let standardized_effect = target_absolute_delta / pooled_stddev;
    if standardized_effect <= f64::EPSILON {
        return PowerEstimate {
            target_relative_improvement_percent,
            estimated_runs_per_side: None,
            reason:
                "sample-size estimate unavailable: target effect is too small for current noise"
                    .to_owned(),
        };
    }

    let estimated = (2.0 * ((1.96 + 0.84) / standardized_effect).powi(2))
        .ceil()
        .clamp(3.0, 30.0) as usize;

    PowerEstimate {
        target_relative_improvement_percent,
        estimated_runs_per_side: Some(estimated),
        reason: format!(
            "normal approximation using pooled_stddev={pooled_stddev:.3}, baseline_median={baseline_median:.3}, target_delta={target_absolute_delta:.3}"
        ),
    }
}

fn finite_values(values: &[f64]) -> Vec<f64> {
    values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect()
}

/// `None` when there is no finite value.
pub fn iqr_f64(values: &[f64]) -> Option<f64> {
    let mut values = finite_values(values);

    let mut q25_values = values.clone();
    let q25 = percentile_nearest_rank_f64(&mut q25_values, 25.0);
    let q75 = percentile_nearest_rank_f64(&mut values, 75.0);
    q25.zip(q75).map(|(q25, q75)| (q75 - q25).max(0.0))
}

pub fn noise_ratio_f64(iqr: f64, median: f64) -> Option<f64> {
    (median.abs() > f64::EPSILON).then_some(iqr / median.abs())
}

/// `None` when there are no values: no samples is not a measurement of zero.
pub fn percentile_nearest_rank_f64(values: &mut [f64], percentile: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }

    values.sort_by(f64::total_cmp);
    let percentile = percentile.clamp(0.0, 100.0);
    let rank = ((percentile / 100.0) * values.len() as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(values.len() - 1);
    Some(values[idx])
}

/// `None` when there is no finite value.
pub fn median_f64(values: &[f64]) -> Option<f64> {
    let mut values = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    values.sort_by(f64::total_cmp);
    values.get(values.len() / 2).copied()
}

pub fn sample_stddev_f64(values: &[f64]) -> f64 {
    let values = values
        .iter()
        .copied()
        .filter(|value| value.is_finite())
        .collect::<Vec<_>>();
    if values.len() < 2 {
        return 0.0;
    }
    let mean = values.iter().sum::<f64>() / values.len() as f64;
    let variance = values
        .iter()
        .map(|value| {
            let diff = value - mean;
            diff * diff
        })
        .sum::<f64>()
        / (values.len() as f64 - 1.0);
    variance.sqrt()
}

pub fn pooled_sample_stddev(left: &[f64], right: &[f64]) -> f64 {
    let left = finite_values(left);
    let right = finite_values(right);
    if left.len() < 2 || right.len() < 2 {
        return 0.0;
    }
    let left_stddev = sample_stddev_f64(&left);
    let right_stddev = sample_stddev_f64(&right);
    let numerator = ((left.len() - 1) as f64 * left_stddev * left_stddev)
        + ((right.len() - 1) as f64 * right_stddev * right_stddev);
    let denominator = (left.len() + right.len() - 2) as f64;
    if denominator <= 0.0 {
        0.0
    } else {
        (numerator / denominator).sqrt()
    }
}

/// Above this many splits the runs are many enough for the bootstrap alone.
const MAX_ENUMERATED_SPLITS: u128 = 200_000;

/// The exact two-sided randomization test on the difference of means: the share of all ways to split the pooled runs
/// into groups of these sizes that differ at least as much as the observed split. `None` when there are too many.
fn exact_permutation_p(baseline: &[f64], tuned: &[f64]) -> Option<f64> {
    let pooled: Vec<f64> = baseline.iter().chain(tuned).copied().collect();
    let (size, chosen) = (pooled.len(), baseline.len());
    if chosen == 0 || chosen == size {
        return None;
    }
    let mut splits = 1_u128;
    for i in 0..chosen {
        splits = splits.checked_mul((size - i) as u128)? / (i as u128 + 1);
        if splits > MAX_ENUMERATED_SPLITS {
            return None;
        }
    }
    let total: f64 = pooled.iter().sum();
    let difference =
        |sum: f64| (sum / chosen as f64 - (total - sum) / (size - chosen) as f64).abs();
    let observed = difference(baseline.iter().sum());
    // Sums taken in another order may differ in the last bits.
    let floor = observed - observed.abs() * 1e-9 - f64::EPSILON;
    let mut picked: Vec<usize> = (0..chosen).collect();
    let (mut extreme, mut counted) = (0_u32, 0_u32);
    loop {
        counted += 1;
        if difference(picked.iter().map(|&i| pooled[i]).sum()) >= floor {
            extreme += 1;
        }
        // The next combination in lexicographic order.
        let Some(at) = (0..chosen).rev().find(|&i| picked[i] != size - chosen + i) else {
            break;
        };
        picked[at] += 1;
        for i in at + 1..chosen {
            picked[i] = picked[i - 1] + 1;
        }
    }
    Some(f64::from(extreme) / f64::from(counted))
}

fn bootstrap_median_delta_ci(
    baseline_values: &[f64],
    tuned_values: &[f64],
    iterations: usize,
    confidence_level: f64,
    seed: u64,
) -> BootstrapConfidenceInterval {
    let mut rng = SplitMix64::new(seed);
    let mut deltas = Vec::with_capacity(iterations);

    for _ in 0..iterations {
        let baseline = resampled_median(baseline_values, &mut rng);
        let tuned = resampled_median(tuned_values, &mut rng);
        deltas.push(baseline - tuned);
    }

    deltas.sort_by(f64::total_cmp);
    let alpha = ((1.0 - confidence_level) / 2.0).clamp(0.0, 0.50);
    let lower_idx = ((alpha * iterations as f64).floor() as usize).min(iterations - 1);
    let upper_idx = (((1.0 - alpha) * iterations as f64).ceil() as usize)
        .saturating_sub(1)
        .min(iterations - 1);

    BootstrapConfidenceInterval {
        confidence_level,
        lower: deltas[lower_idx],
        upper: deltas[upper_idx],
        iterations,
    }
}

fn resampled_median(values: &[f64], rng: &mut SplitMix64) -> f64 {
    let mut sample = Vec::with_capacity(values.len());
    for _ in 0..values.len() {
        let idx = rng.next_index(values.len());
        sample.push(values[idx]);
    }
    median_f64(&sample).unwrap_or(f64::NAN)
}

fn metric_seed(metric: &str, baseline_len: usize, tuned_len: usize) -> u64 {
    let mut seed = 0x9E37_79B9_7F4A_7C15u64 ^ ((baseline_len as u64) << 32) ^ tuned_len as u64;
    for byte in metric.as_bytes() {
        seed = seed.rotate_left(5) ^ u64::from(*byte);
        seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    }
    seed
}

struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn next_index(&mut self, len: usize) -> usize {
        if len <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % len
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_reports_not_enough_samples() {
        let comparison = compare_lower_is_better_metric("score", "points", &[100.0], &[80.0]);

        assert!(!comparison.enough_samples);
        assert!(comparison.bootstrap_ci95.is_none());
        assert!(comparison.not_enough_samples_reason.is_some());
    }

    #[test]
    fn bootstrap_ci_excludes_zero_for_clear_improvement() {
        let comparison = compare_lower_is_better_metric(
            "score",
            "points",
            &[110.0, 120.0, 130.0, 140.0, 150.0],
            &[70.0, 80.0, 90.0, 100.0, 110.0],
        );

        assert!(comparison.enough_samples);
        assert!(comparison.effect_size.is_some());
        assert!(comparison.statistically_significant);
        assert!(comparison.bootstrap_ci95.unwrap().lower > 0.0);
    }

    #[test]
    fn the_exact_test_counts_every_split_of_the_runs() {
        // Four against four, fully separated: only the observed split and its mirror differ this much.
        let p = exact_permutation_p(&[11.0, 12.0, 13.0, 14.0], &[1.0, 2.0, 3.0, 4.0]).unwrap();
        assert!((p - 2.0 / 70.0).abs() < 1e-12, "{p}");
        // Interleaved runs: most splits differ as much.
        let p = exact_permutation_p(&[1.0, 3.0, 5.0, 7.0], &[2.0, 4.0, 6.0, 8.0]).unwrap();
        assert!(p > 0.5, "{p}");
        assert_eq!(exact_permutation_p(&[1.0; 40], &[2.0; 40]), None);
    }

    #[test]
    fn a_difference_one_outlier_makes_is_not_significant() {
        // Three of the four tuned runs equal the baseline: many re-splits differ as much.
        let comparison = compare_lower_is_better_metric(
            "score",
            "points",
            &[10.0, 10.0, 10.0, 10.0],
            &[10.0, 10.0, 10.0, 1.0],
        );
        assert!(!comparison.statistically_significant);
    }

    #[test]
    fn formal_metric_records_samples_iqr_noise_and_values_for_html_charts() {
        let comparison = compare_lower_is_better_metric(
            "score",
            "points",
            &[100.0, 110.0, 120.0, f64::NAN],
            &[70.0, 75.0, 80.0],
        );

        assert_eq!(comparison.baseline_samples, 3);
        assert_eq!(comparison.tuned_samples, 3);
        assert_eq!(comparison.baseline_values, vec![100.0, 110.0, 120.0]);
        assert_eq!(comparison.tuned_values, vec![70.0, 75.0, 80.0]);
        assert!(comparison.baseline_iqr > 0.0);
        assert!(comparison.tuned_iqr > 0.0);
        assert!(comparison.baseline_noise_ratio.is_some());
        assert!(comparison.tuned_noise_ratio.is_some());
    }

    #[test]
    fn formal_metric_marks_low_sample_comparison_underpowered() {
        let comparison =
            compare_lower_is_better_metric("score", "points", &[100.0, 110.0], &[90.0, 95.0]);

        assert!(!comparison.enough_samples);
        assert!(comparison.underpowered);
        assert!(
            comparison
                .uncertainty_warnings
                .iter()
                .any(|warning| warning.contains("not enough samples"))
        );
    }

    #[test]
    fn formal_metric_marks_ci_crossing_zero_underpowered() {
        let comparison = compare_lower_is_better_metric(
            "score",
            "points",
            &[100.0, 101.0, 102.0, 103.0, 104.0],
            &[99.0, 102.0, 103.0, 104.0, 105.0],
        );

        assert!(comparison.enough_samples);
        assert!(comparison.bootstrap_ci95.is_some());
        assert!(comparison.underpowered || !comparison.statistically_significant);
    }

    #[test]
    fn power_estimate_recommends_more_runs_for_noisy_small_effect() {
        let estimate = estimate_runs_per_side_for_effect(
            &[70.0, 90.0, 100.0, 120.0, 130.0],
            &[72.0, 92.0, 99.0, 118.0, 128.0],
            10.0,
        );

        assert!(estimate.estimated_runs_per_side.is_some());
        assert!(estimate.estimated_runs_per_side.unwrap() > 5);
        assert!(estimate.reason.contains("pooled_stddev"));
    }

    #[test]
    fn power_estimate_is_unavailable_for_zero_variance_or_missing_samples() {
        let zero_variance = estimate_runs_per_side_for_effect(&[100.0, 100.0], &[90.0, 90.0], 10.0);
        let missing_samples = estimate_runs_per_side_for_effect(&[100.0], &[90.0], 10.0);

        assert!(zero_variance.estimated_runs_per_side.is_none());
        assert!(missing_samples.estimated_runs_per_side.is_none());
    }
}
