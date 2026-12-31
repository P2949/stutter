//! A regression check over repeated runs on each side (PLAN R2-08). One run against one run cannot say how much a run
//! varies; with several, a task has regressed only when its median moved past the threshold and every current run is
//! worse than every baseline run, which for runs of one unchanged system happens with probability 1/C(n+m, m).

use super::{
    regression::{
        ComparisonScope, ensure_comparable_sessions, ensure_enough_samples, ensure_identified,
        ensure_quality,
    },
    *,
};
use crate::summary::{AggregatedTaskSummary, TaskIdentitySummary};

/// Fewer runs than this on either side cannot separate the two below 1 in 70.
pub const MIN_REPEATED_RUNS: usize = 4;

#[derive(Clone, Debug, Serialize)]
pub struct RepeatedCheckSummary {
    pub schema_version: u32,
    pub passed: bool,
    pub baseline_runs: usize,
    pub current_runs: usize,
    /// The chance that runs of one unchanged system separate completely in the worse direction, per task and metric.
    pub separation_probability: f64,
    pub violations: Vec<RepeatedFinding>,
    /// Medians past the threshold with overlapping runs: neither a regression nor a pass.
    pub inconclusive: Vec<RepeatedFinding>,
}

#[derive(Clone, Debug, Serialize)]
pub struct RepeatedFinding {
    pub metric: RegressionMetric,
    pub comm: String,
    pub process_comm: String,
    pub class: TaskClass,
    pub median_delta_ns: i64,
    pub threshold_ns: i64,
}

type Tasks = BTreeMap<TaskIdentitySummary, AggregatedTaskSummary>;

fn median_ns(values: &[u64]) -> i64 {
    let mut values = values.to_vec();
    values.sort_unstable();
    let upper = values.len() / 2;
    let low = values[(values.len() - 1) / 2];
    i64::try_from(low + (values[upper] - low) / 2).unwrap_or(i64::MAX)
}

/// 1 / C(n+m, m).
fn separation_probability(n: usize, m: usize) -> f64 {
    (1..=m).fold(1.0, |p, k| p * k as f64 / (n + k) as f64)
}

fn load_side(
    paths: &[PathBuf],
    first: &mut Option<SessionFile>,
    scope: ComparisonScope,
) -> anyhow::Result<Vec<Tasks>> {
    paths
        .iter()
        .map(|path| {
            let session = session_io::load_session(path)?;
            if let Some(first) = first.as_ref() {
                ensure_comparable_sessions(first, &session)?;
            }
            ensure_identified(&session, scope)?;
            ensure_quality("repeated", path, &session)?;
            ensure_enough_samples("repeated", &session, scope.filter_class)?;
            let tasks = crate::report::diff::aggregate_tasks(&session, scope.filter_class);
            first.get_or_insert(session);
            Ok(tasks)
        })
        .collect()
}

/// The findings of one metric: `(violations, inconclusive)`.
fn judge(
    baseline: &[Tasks],
    current: &[Tasks],
    scope: ComparisonScope,
    metric: RegressionMetric,
    threshold_ns: i64,
    found: &mut (Vec<RepeatedFinding>, Vec<RepeatedFinding>),
) -> anyhow::Result<()> {
    let value = |task: &AggregatedTaskSummary| match metric {
        RegressionMetric::P99 => task.p99_ns,
        RegressionMetric::Max => task.max_ns,
    };
    let of = |side: &[Tasks], id: &TaskIdentitySummary| {
        side.iter()
            .map(|tasks| tasks.get(id).filter(|task| task.scored).map(value))
            .collect::<Option<Vec<_>>>()
    };
    let seen = |side: &[Tasks], id: &TaskIdentitySummary| {
        side.iter()
            .filter_map(|tasks| tasks.get(id).filter(|task| task.scored).map(value))
            .collect::<Vec<_>>()
    };
    let identities = baseline
        .iter()
        .chain(current)
        .flat_map(Tasks::keys)
        .collect::<BTreeSet<_>>();
    let mut compared = 0usize;
    for id in identities {
        let (before, after) = (of(baseline, id), of(current, id));
        let (delta, separated) = match (before, after) {
            (Some(before), Some(after)) => {
                compared += 1;
                let worst_before = before.iter().copied().max().unwrap_or(0);
                let best_after = after.iter().copied().min().unwrap_or(0);
                (
                    median_ns(&after).saturating_sub(median_ns(&before)),
                    best_after > worst_before,
                )
            }
            // A task in every baseline run and missing from a current one was not measured.
            (Some(_), None) => {
                anyhow::ensure!(
                    scope.allow_removed_tasks,
                    "regression_check_failed: task {} was not measured in every current run (see --allow-removed-tasks)",
                    id.comm
                );
                continue;
            }
            // A task new in every current run is judged against the threshold itself.
            (None, Some(after)) if baseline.iter().all(|tasks| !tasks.contains_key(id)) => {
                (median_ns(&after), true)
            }
            _ => {
                let (before, after) = (seen(baseline, id), seen(current, id));
                if after.is_empty() {
                    // Only in some baseline runs and in no current one: removed all the same.
                    anyhow::ensure!(
                        before.is_empty() || scope.allow_removed_tasks,
                        "regression_check_failed: task {} was measured in no current run (see --allow-removed-tasks)",
                        id.comm
                    );
                    continue;
                }
                // Too few runs hold it to show separation: a worsening beyond the threshold is inconclusive.
                let worse = if before.is_empty() {
                    median_ns(&after)
                } else {
                    median_ns(&after).saturating_sub(median_ns(&before))
                };
                (worse, false)
            }
        };
        if delta > threshold_ns {
            let finding = RepeatedFinding {
                metric,
                comm: id.comm.clone(),
                process_comm: id.process_comm.clone(),
                class: id.class,
                median_delta_ns: delta,
                threshold_ns,
            };
            if separated {
                found.0.push(finding);
            } else {
                found.1.push(finding);
            }
        }
    }
    anyhow::ensure!(
        compared > 0,
        "regression_check_failed: no task was measured in every run"
    );
    Ok(())
}

pub fn compare_repeated(
    baselines: &[PathBuf],
    currents: &[PathBuf],
    max_regression_p99_ms: Option<f64>,
    max_max_regression_ms: Option<f64>,
    scope: ComparisonScope,
) -> anyhow::Result<RepeatedCheckSummary> {
    let thresholds = [
        (RegressionMetric::P99, max_regression_p99_ms),
        (RegressionMetric::Max, max_max_regression_ms),
    ];
    anyhow::ensure!(
        thresholds
            .iter()
            .filter_map(|(_, ms)| *ms)
            .all(|ms| ms.is_finite() && ms >= 0.0),
        "regression_check_failed: thresholds must be finite and non-negative"
    );
    anyhow::ensure!(
        baselines.len() >= MIN_REPEATED_RUNS && currents.len() >= MIN_REPEATED_RUNS,
        "regression_check_failed: repeated comparison needs at least {MIN_REPEATED_RUNS} runs on each side"
    );
    let distinct = baselines
        .iter()
        .chain(currents)
        .map(std::fs::canonicalize)
        .collect::<Result<BTreeSet<_>, _>>()?;
    anyhow::ensure!(
        distinct.len() == baselines.len() + currents.len(),
        "regression_check_failed: a run is named twice"
    );
    let mut first = None;
    let before = load_side(baselines, &mut first, scope)?;
    let after = load_side(currents, &mut first, scope)?;
    let mut found = (Vec::new(), Vec::new());
    for (metric, ms) in thresholds {
        if let Some(ms) = ms {
            judge(&before, &after, scope, metric, ms_to_ns_i64(ms), &mut found)?;
        }
    }
    let (violations, inconclusive) = found;
    Ok(RepeatedCheckSummary {
        schema_version: super::regression::REGRESSION_CHECK_SCHEMA_VERSION,
        passed: violations.is_empty() && inconclusive.is_empty(),
        baseline_runs: before.len(),
        current_runs: after.len(),
        separation_probability: separation_probability(before.len(), after.len()),
        violations,
        inconclusive,
    })
}

pub fn check_repeated_regression(
    baselines: &[PathBuf],
    currents: &[PathBuf],
    max_regression_p99_ms: Option<f64>,
    max_max_regression_ms: Option<f64>,
    json: bool,
    scope: ComparisonScope,
) -> anyhow::Result<()> {
    let output = compare_repeated(
        baselines,
        currents,
        max_regression_p99_ms,
        max_max_regression_ms,
        scope,
    )?;
    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        println!(
            "repeated regression check: {} baseline and {} current runs, separation probability {:.4}",
            output.baseline_runs, output.current_runs, output.separation_probability
        );
        for (what, findings) in [
            ("regressed", &output.violations),
            ("inconclusive", &output.inconclusive),
        ] {
            for finding in findings {
                println!(
                    "{what}: {:?} comm={} process={} median_delta={} max_allowed={}",
                    finding.metric,
                    finding.comm,
                    finding.process_comm,
                    format_latency_signed(finding.median_delta_ns),
                    format_latency(finding.threshold_ns as u64)
                );
            }
        }
    }
    anyhow::ensure!(
        output.violations.is_empty(),
        "regression_check_failed: {} regressed across every run",
        output.violations.len()
    );
    anyhow::ensure!(
        output.inconclusive.is_empty(),
        "regression_check_inconclusive: {} medians passed the threshold but the runs overlap",
        output.inconclusive.len()
    );
    Ok(())
}
