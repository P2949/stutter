use super::*;

/// Raised when a key of the `report --check --json` document is renamed, removed or changes meaning.
pub const REGRESSION_CHECK_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize)]
pub struct RegressionCheckSummary {
    pub schema_version: u32,
    pub passed: bool,
    pub baseline_path: PathBuf,
    pub current_path: PathBuf,
    pub max_regression_p99_ms: Option<f64>,
    pub max_max_regression_ms: Option<f64>,
    pub violations: Vec<RegressionViolation>,
    pub diff: RunDiffSummary,
}

#[derive(Clone, Debug, Serialize)]
pub struct RegressionViolation {
    pub metric: RegressionMetric,
    pub comm: String,
    pub process_comm: String,
    pub class: TaskClass,
    pub delta_ns: i64,
    pub threshold_ns: i64,
    pub new_task: bool,
    /// The sampling interval of each run's p99 for this task, for a p99 violation of complete histograms. Intervals
    /// that overlap mean the runs' samples do not tell the two p99s apart.
    pub baseline_p99_interval_ns: Option<[u64; 2]>,
    pub current_p99_interval_ns: Option<[u64; 2]>,
    /// A p99 of fewer samples than the floor in either run: it is close to the worst sample, so the check fails as
    /// inconclusive rather than calling the task regressed.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub too_few_samples: bool,
}

/// Which tasks a check compares, and what it may overlook.
#[derive(Clone, Copy, Debug, Default)]
pub struct ComparisonScope {
    pub filter_class: Option<TaskClass>,
    /// A scored baseline task absent from the current run is otherwise a failure: it was not measured.
    pub allow_removed_tasks: bool,
    /// Runs that name no workload, scenario or route are otherwise a failure: nothing shows they ran the same thing.
    pub allow_unlabeled: bool,
}

pub(super) fn ensure_identified(
    session: &SessionFile,
    scope: ComparisonScope,
) -> anyhow::Result<()> {
    let core = &session.core;
    anyhow::ensure!(
        scope.allow_unlabeled
            || [
                &core.workload_label,
                &core.scenario_name,
                &core.scenario_hash,
                &core.route_label,
            ]
            .iter()
            .any(|label| label.is_some()),
        "regression_check_failed: the runs name no workload, scenario or route (see --allow-unlabeled)"
    );
    Ok(())
}

fn ensure_distinct(baseline: &Path, current: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        std::fs::canonicalize(baseline)? != std::fs::canonicalize(current)?,
        "regression_check_failed: baseline and current are the same run"
    );
    Ok(())
}

/// A run that lost events, or measured another workload, says nothing about a regression.
pub(super) fn ensure_comparable_sessions(
    baseline: &SessionFile,
    current: &SessionFile,
) -> anyhow::Result<()> {
    for (name, session) in [("baseline", baseline), ("current", current)] {
        anyhow::ensure!(
            session.core.intervals_dropped == 0 && session.core.drop_counters.total() == 0,
            "regression_check_failed: the {name} run lost events"
        );
    }
    anyhow::ensure!(
        baseline.core.schema_version == current.core.schema_version
            && !current
                .core
                .schema_version
                .is_newer_than(crate::recorder::SESSION_SCHEMA_VERSION),
        "regression_check_failed: the runs' session schemas differ or are newer than this stutter binary"
    );
    // Kernels may differ: that is often what is being compared. The hardware and the length may not.
    let hardware = |session: &SessionFile| {
        let metadata = &session.core.metadata;
        let topology = metadata
            .cpu_topology
            .iter()
            .map(|cpu| {
                (
                    cpu.cpu,
                    cpu.core_id.clone(),
                    cpu.physical_package_id.clone(),
                )
            })
            .collect::<Vec<_>>();
        (metadata.cpu_possible.clone(), topology)
    };
    anyhow::ensure!(
        hardware(baseline) == hardware(current),
        "regression_check_failed: the runs were recorded on different CPU hardware"
    );
    // The maximum grows with the length of a run.
    let (short, long) = (
        baseline.core.duration_ms.min(current.core.duration_ms),
        baseline.core.duration_ms.max(current.core.duration_ms),
    );
    anyhow::ensure!(
        long <= short.saturating_mul(2),
        "regression_check_failed: one run is more than twice as long as the other ({short} ms and {long} ms)"
    );
    for (field, before, after) in [
        (
            "workload_label",
            &baseline.core.workload_label,
            &current.core.workload_label,
        ),
        (
            "scenario_name",
            &baseline.core.scenario_name,
            &current.core.scenario_name,
        ),
        (
            "route_label",
            &baseline.core.route_label,
            &current.core.route_label,
        ),
        (
            "scenario_hash",
            &baseline.core.scenario_hash,
            &current.core.scenario_hash,
        ),
    ] {
        anyhow::ensure!(
            before == after,
            "regression_check_failed: {field} differs ({before:?} and {after:?})"
        );
    }
    Ok(())
}

pub(super) fn ensure_quality(name: &str, path: &Path, session: &SessionFile) -> anyhow::Result<()> {
    let validation = session_io::validate_run_dir_shallow(path)?;
    let quality = data_quality_summary(session, &validation);
    anyhow::ensure!(
        quality.level != DataQualityLevel::Low,
        "regression_check_failed: the {name} run is of low quality ({})",
        quality.reasons.join("; ")
    );
    Ok(())
}

fn ensure_population(diff: &RunDiffSummary, allow_removed_tasks: bool) -> anyhow::Result<()> {
    anyhow::ensure!(
        diff.compared_tasks > 0,
        "regression_check_failed: no task was measured in both runs"
    );
    let removed = diff.removed_tasks.iter().filter(|task| task.scored).count();
    anyhow::ensure!(
        allow_removed_tasks || removed == 0,
        "regression_check_failed: {removed} scored baseline tasks were not measured in the current run (see --allow-removed-tasks)"
    );
    Ok(())
}

/// Below this many wakeups measured, a run's 99th percentile is its worst sample or close to it.
const MIN_CHECKED_SAMPLES: u64 = 100;

/// Only the samples the check judges count: those of the chosen class, or else of the tasks that are scored. A busy
/// background task says nothing about how well the game was measured.
pub(super) fn ensure_enough_samples(
    name: &str,
    session: &SessionFile,
    filter_class: Option<TaskClass>,
) -> anyhow::Result<()> {
    let samples = diff::aggregate_tasks(session, filter_class)
        .values()
        .filter(|task| filter_class.is_some() || task.scored)
        .map(|task| task.samples)
        .fold(0_u64, u64::saturating_add);
    anyhow::ensure!(
        samples >= MIN_CHECKED_SAMPLES,
        "regression_check_failed: the {name} run measured {samples} judged samples, fewer than {MIN_CHECKED_SAMPLES}"
    );
    Ok(())
}

pub fn check_regression(
    path_baseline: &Path,
    path_current: &Path,
    max_regression_p99_ms: Option<f64>,
    max_max_regression_ms: Option<f64>,
    json: bool,
    top: usize,
    scope: ComparisonScope,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        [max_regression_p99_ms, max_max_regression_ms]
            .into_iter()
            .flatten()
            .all(|ms| ms.is_finite() && ms >= 0.0),
        "regression_check_failed: thresholds must be finite and non-negative"
    );
    let baseline = session_io::load_session(path_baseline)?;
    let current = session_io::load_session(path_current)?;
    ensure_distinct(path_baseline, path_current)?;
    ensure_comparable_sessions(&baseline, &current)?;
    ensure_identified(&baseline, scope)?;
    ensure_quality("baseline", path_baseline, &baseline)?;
    ensure_quality("current", path_current, &current)?;
    ensure_enough_samples("baseline", &baseline, scope.filter_class)?;
    ensure_enough_samples("current", &current, scope.filter_class)?;
    let diff = run_diff_summary_from_sessions(
        path_baseline,
        path_current,
        &baseline,
        &current,
        scope.filter_class,
    );
    ensure_population(&diff, scope.allow_removed_tasks)?;
    let mut violations = Vec::new();

    if let Some(threshold_ms) = max_regression_p99_ms {
        let threshold_ns = ms_to_ns_i64(threshold_ms);
        for delta in diff
            .regressions
            .iter()
            .filter(|delta| delta.delta_p99_ns > threshold_ns)
        {
            violations.push(violation_from_delta(
                RegressionMetric::P99,
                delta,
                delta.delta_p99_ns,
                threshold_ns,
            ));
        }
        for task in diff
            .new_scored_tasks
            .iter()
            .filter(|task| task.p99_ns as i64 > threshold_ns)
        {
            violations.push(RegressionViolation {
                metric: RegressionMetric::P99,
                comm: task.identity.comm.clone(),
                process_comm: task.identity.process_comm.clone(),
                class: task.identity.class,
                delta_ns: task.p99_ns as i64,
                threshold_ns,
                new_task: true,
                baseline_p99_interval_ns: None,
                current_p99_interval_ns: None,
                too_few_samples: false,
            });
        }
    }

    if let Some(threshold_ms) = max_max_regression_ms {
        let threshold_ns = ms_to_ns_i64(threshold_ms);
        for delta in diff
            .regressions
            .iter()
            .filter(|delta| delta.delta_max_ns > threshold_ns)
        {
            violations.push(violation_from_delta(
                RegressionMetric::Max,
                delta,
                delta.delta_max_ns,
                threshold_ns,
            ));
        }
        for task in diff
            .new_scored_tasks
            .iter()
            .filter(|task| task.max_ns as i64 > threshold_ns)
        {
            violations.push(RegressionViolation {
                metric: RegressionMetric::Max,
                comm: task.identity.comm.clone(),
                process_comm: task.identity.process_comm.clone(),
                class: task.identity.class,
                delta_ns: task.max_ns as i64,
                threshold_ns,
                new_task: true,
                baseline_p99_interval_ns: None,
                current_p99_interval_ns: None,
                too_few_samples: false,
            });
        }
    }

    let thin = |session: &SessionFile, violation: &RegressionViolation| {
        diff::aggregate_tasks(session, scope.filter_class)
            .iter()
            .any(|(identity, task)| {
                identity.class == violation.class
                    && identity.process_comm == violation.process_comm
                    && identity.comm == violation.comm
                    && task.samples < MIN_CHECKED_SAMPLES
            })
    };
    for violation in violations
        .iter_mut()
        .filter(|violation| matches!(violation.metric, RegressionMetric::P99))
    {
        let interval = |session: &SessionFile| {
            diff::analysis::p99_interval_ns(
                session,
                violation.class,
                &violation.process_comm,
                &violation.comm,
            )
        };
        (
            violation.baseline_p99_interval_ns,
            violation.current_p99_interval_ns,
        ) = (interval(&baseline), interval(&current));
        violation.too_few_samples = thin(&current, violation) || thin(&baseline, violation);
    }

    violations.sort_by_key(|violation| {
        (
            violation.too_few_samples,
            std::cmp::Reverse(violation.delta_ns),
        )
    });
    let passed = violations.is_empty();
    let output = RegressionCheckSummary {
        schema_version: REGRESSION_CHECK_SCHEMA_VERSION,
        passed,
        baseline_path: path_baseline.to_path_buf(),
        current_path: path_current.to_path_buf(),
        max_regression_p99_ms,
        max_max_regression_ms,
        violations,
        diff: diff.limited(top),
    };

    if json {
        println!("{}", serde_json::to_string_pretty(&output)?);
    } else {
        print!("{}", render_check_summary(&output, top));
    }

    if !output.passed {
        if let Some(first) = output.violations.first() {
            anyhow::ensure!(
                !first.too_few_samples,
                "regression_check_inconclusive: only tasks measured fewer than {MIN_CHECKED_SAMPLES} times passed the threshold, such as comm={} process={}",
                first.comm,
                first.process_comm
            );
            anyhow::bail!(
                "regression_check_failed metric={:?} regressed_by={} comm={} process={} max_allowed={}",
                first.metric,
                format_latency_signed(first.delta_ns),
                first.comm,
                first.process_comm,
                format_latency(first.threshold_ns as u64)
            );
        }
        anyhow::bail!("regression_check_failed");
    }

    Ok(())
}

#[cfg(test)]
pub fn check_percentile_regression(
    path_baseline: &Path,
    path_current: &Path,
    max_regression_p99_ms: f64,
) -> anyhow::Result<()> {
    check_regression(
        path_baseline,
        path_current,
        Some(max_regression_p99_ms),
        None,
        false,
        10,
        ComparisonScope {
            allow_unlabeled: true,
            ..Default::default()
        },
    )
}

#[cfg(test)]
mod population_tests {
    use super::*;
    use crate::summary::model::AggregatedTaskSummary;

    fn diff(compared_tasks: usize, removed_tasks: Vec<AggregatedTaskSummary>) -> RunDiffSummary {
        RunDiffSummary {
            baseline_path: PathBuf::from("run-a"),
            current_path: PathBuf::from("run-b"),
            baseline_run_name: None,
            current_run_name: None,
            baseline_duration_ms: 1000,
            current_duration_ms: 1000,
            filter_class: None,
            compared_tasks,
            worst_p99_regression: None,
            worst_max_regression: None,
            regressions: Vec::new(),
            improvements: Vec::new(),
            new_scored_tasks: Vec::new(),
            new_tasks: Vec::new(),
            removed_tasks,
        }
    }

    fn removed(scored: bool) -> AggregatedTaskSummary {
        AggregatedTaskSummary {
            identity: crate::summary::model::TaskIdentitySummary {
                class: crate::process_tree::TaskClass::Game,
                process_comm: "game".to_owned(),
                comm: "render".to_owned(),
            },
            samples: 10,
            p99_ns: 1,
            max_ns: 1,
            over_1ms: 0,
            over_2ms: 0,
            over_5ms: 0,
            scored,
        }
    }

    #[test]
    fn a_run_with_too_few_samples_for_a_percentile_fails_the_check() {
        let error = ensure_enough_samples("current", &SessionFile::default(), None).unwrap_err();
        assert!(error.to_string().contains("fewer than 100"), "{error}");
    }

    #[test]
    fn a_comparison_of_nothing_is_a_failed_check_not_a_pass() {
        for allow_removed in [false, true] {
            let error = ensure_population(&diff(0, Vec::new()), allow_removed).unwrap_err();
            assert!(
                error.to_string().contains("no task was measured"),
                "{error}"
            );
        }
    }

    #[test]
    fn removed_scored_tasks_fail_unless_explicitly_allowed() {
        let gone = diff(1, vec![removed(true)]);
        let error = ensure_population(&gone, false).unwrap_err();
        assert!(
            error.to_string().contains("1 scored baseline tasks"),
            "{error}"
        );
        ensure_population(&gone, true).unwrap();
        ensure_population(&diff(1, vec![removed(false)]), false).unwrap();
    }
}
