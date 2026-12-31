use std::{collections::BTreeMap, path::Path};

use stutter_report::diff::{ReportDiffTask, ReportTaskDelta, diff_report_task_sets};

use super::model::{RunDiffSummary, TaskDeltaSummary};
use crate::{
    process_tree::TaskClass,
    recorder::SessionFile,
    scorer, session_io,
    summary::{AggregatedTaskSummary, TaskIdentitySummary},
};

pub fn build_run_diff_summary(
    baseline_path: &Path,
    current_path: &Path,
    filter_class: Option<TaskClass>,
) -> anyhow::Result<RunDiffSummary> {
    let baseline = session_io::load_session(baseline_path)?;
    let current = session_io::load_session(current_path)?;
    crate::report::load::refuse_newer_schema(baseline_path, &baseline)?;
    crate::report::load::refuse_newer_schema(current_path, &current)?;
    Ok(run_diff_summary_from_sessions(
        baseline_path,
        current_path,
        &baseline,
        &current,
        filter_class,
    ))
}

pub fn run_diff_summary_from_sessions(
    baseline_path: &Path,
    current_path: &Path,
    baseline: &SessionFile,
    current: &SessionFile,
    filter_class: Option<TaskClass>,
) -> RunDiffSummary {
    let baseline_tasks = aggregate_tasks(baseline, filter_class);
    let current_tasks = aggregate_tasks(current, filter_class);
    let diff = diff_report_task_sets(
        baseline_tasks
            .values()
            .map(report_task_from_aggregate)
            .collect(),
        current_tasks
            .values()
            .map(report_task_from_aggregate)
            .collect(),
    );

    RunDiffSummary {
        baseline_path: baseline_path.to_path_buf(),
        current_path: current_path.to_path_buf(),
        baseline_run_name: baseline.core.run_name.clone(),
        current_run_name: current.core.run_name.clone(),
        baseline_duration_ms: baseline.core.duration_ms,
        current_duration_ms: current.core.duration_ms,
        filter_class,
        compared_tasks: diff.compared_tasks,
        worst_p99_regression: diff.worst_p99_regression.map(task_delta_from_report),
        worst_max_regression: diff.worst_max_regression.map(task_delta_from_report),
        regressions: diff
            .regressions
            .into_iter()
            .map(task_delta_from_report)
            .collect(),
        improvements: diff
            .improvements
            .into_iter()
            .map(task_delta_from_report)
            .collect(),
        new_scored_tasks: diff
            .new_scored_tasks
            .into_iter()
            .map(aggregate_from_report_task)
            .collect(),
        new_tasks: diff
            .new_tasks
            .into_iter()
            .map(aggregate_from_report_task)
            .collect(),
        removed_tasks: diff
            .removed_tasks
            .into_iter()
            .map(aggregate_from_report_task)
            .collect(),
    }
}

/// The nearest-rank p99 of the members' pooled histograms: the upper bound of the bucket it falls in, capped by the
/// largest latency. `None` when a member has no complete histogram or the buckets differ, leaving the worst member's
/// p99, which never understates it.
fn pooled_p99(members: &[&crate::recorder::RecordedLatency]) -> Option<u64> {
    pooled_rank(members, |samples| (samples * 99).div_ceil(100))
}

/// A 95 % sampling interval of a task's p99: the buckets of the ranks 1.96 binomial standard deviations either side
/// of the 99th percentile. It takes the samples as independent, so it is no narrower than the truth warrants only
/// for a workload without bursts. `None` without complete histograms.
pub(crate) fn p99_interval_ns(
    session: &SessionFile,
    class: TaskClass,
    process_comm: &str,
    comm: &str,
) -> Option<[u64; 2]> {
    let members = session
        .tasks
        .iter()
        .filter(|task| {
            task.latency.samples > 0
                && task.class == class
                && task.process_comm == process_comm
                && task.comm == comm
        })
        .map(|task| &task.latency)
        .collect::<Vec<_>>();
    let samples = members
        .iter()
        .map(|member| u128::from(member.samples))
        .sum::<u128>();
    // 1.96 * sqrt(n * 0.99 * 0.01), rounded up, in integers.
    let half = (samples * 99 * 196 * 196).div_ceil(100_000_000).isqrt() + 1;
    let centre = (samples * 99).div_ceil(100);
    Some([
        pooled_rank(&members, |_| centre.saturating_sub(half).max(1))?,
        pooled_rank(&members, |_| (centre + half).min(samples))?,
    ])
}

fn pooled_rank(
    members: &[&crate::recorder::RecordedLatency],
    rank: impl Fn(u128) -> u128,
) -> Option<u64> {
    let bounds = |member: &crate::recorder::RecordedLatency| {
        member
            .histogram
            .iter()
            .map(|bucket| bucket.upper_bound_ns)
            .collect::<Vec<_>>()
    };
    let first = bounds(members.first()?);
    let mut counts = vec![0_u64; first.len()];
    let (mut samples, mut max_ns) = (0_u64, 0_u64);
    for member in members {
        let held = member
            .histogram
            .iter()
            .map(|bucket| bucket.count)
            .sum::<u64>();
        if bounds(member) != first || held != member.samples {
            return None;
        }
        for (count, bucket) in counts.iter_mut().zip(&member.histogram) {
            *count = count.saturating_add(bucket.count);
        }
        samples = samples.saturating_add(member.samples);
        max_ns = max_ns.max(member.max_ns);
    }
    let rank = rank(u128::from(samples));
    let mut cumulative = 0_u128;
    for (bound, count) in first.iter().zip(counts) {
        cumulative += u128::from(count);
        if cumulative >= rank {
            return Some(bound.unwrap_or(max_ns).min(max_ns));
        }
    }
    None
}

pub(crate) fn aggregate_tasks(
    session: &SessionFile,
    filter_class: Option<TaskClass>,
) -> BTreeMap<TaskIdentitySummary, AggregatedTaskSummary> {
    let mut tasks = BTreeMap::<TaskIdentitySummary, AggregatedTaskSummary>::new();
    let mut pools = BTreeMap::<TaskIdentitySummary, Vec<&crate::recorder::RecordedLatency>>::new();
    for task in session
        .tasks
        .iter()
        .filter(|task| task.latency.samples > 0)
        .filter(|task| filter_class.is_none_or(|class| task.class == class))
    {
        let identity = TaskIdentitySummary {
            class: task.class,
            process_comm: task.process_comm.clone(),
            comm: task.comm.clone(),
        };
        pools
            .entry(identity.clone())
            .or_default()
            .push(&task.latency);
        let entry = tasks
            .entry(identity.clone())
            .or_insert_with(|| AggregatedTaskSummary {
                identity,
                samples: 0,
                p99_ns: 0,
                max_ns: 0,
                over_1ms: 0,
                over_2ms: 0,
                over_5ms: 0,
                scored: scorer::class_contributes_to_score(task.class),
            });
        entry.samples = entry.samples.saturating_add(task.latency.samples);
        entry.p99_ns = entry.p99_ns.max(task.latency.p99_ns);
        entry.max_ns = entry.max_ns.max(task.latency.max_ns);
        entry.over_1ms = entry.over_1ms.saturating_add(task.latency.over_1ms);
        entry.over_2ms = entry.over_2ms.saturating_add(task.latency.over_2ms);
        entry.over_5ms = entry.over_5ms.saturating_add(task.latency.over_5ms);
    }
    for (identity, members) in &pools {
        if members.len() > 1
            && let Some(entry) = tasks.get_mut(identity)
            && let Some(p99) = pooled_p99(members)
        {
            entry.p99_ns = p99;
        }
    }
    tasks
}

fn report_task_from_aggregate(task: &AggregatedTaskSummary) -> ReportDiffTask<TaskIdentitySummary> {
    ReportDiffTask {
        identity: task.identity.clone(),
        samples: task.samples,
        p95_ns: None,
        p99_ns: task.p99_ns,
        max_ns: task.max_ns,
        over_1ms: task.over_1ms,
        over_2ms: task.over_2ms,
        over_5ms: task.over_5ms,
        scored: task.scored,
    }
}

fn aggregate_from_report_task(task: ReportDiffTask<TaskIdentitySummary>) -> AggregatedTaskSummary {
    AggregatedTaskSummary {
        identity: task.identity,
        samples: task.samples,
        p99_ns: task.p99_ns,
        max_ns: task.max_ns,
        over_1ms: task.over_1ms,
        over_2ms: task.over_2ms,
        over_5ms: task.over_5ms,
        scored: task.scored,
    }
}

fn task_delta_from_report(delta: ReportTaskDelta<TaskIdentitySummary>) -> TaskDeltaSummary {
    TaskDeltaSummary {
        identity: delta.identity,
        baseline_samples: delta.baseline_samples,
        current_samples: delta.current_samples,
        baseline_p99_ns: delta.baseline_p99_ns,
        current_p99_ns: delta.current_p99_ns,
        delta_p99_ns: delta.delta_p99_ns,
        baseline_max_ns: delta.baseline_max_ns,
        current_max_ns: delta.current_max_ns,
        delta_max_ns: delta.delta_max_ns,
        baseline_over_1ms: delta.baseline_over_1ms,
        current_over_1ms: delta.current_over_1ms,
        delta_over_1ms: delta.delta_over_1ms,
    }
}

#[cfg(test)]
mod pooled_tests {
    use super::*;

    #[test]
    fn a_group_p99_is_the_pooled_distributions_not_its_worst_members() {
        let member = |counts: [u64; 2]| -> crate::recorder::RecordedLatency {
            let bucket = |bound: u64, count: u64| {
                serde_json::from_value(serde_json::json!({"upper_bound_ns": bound, "count": count}))
                    .unwrap()
            };
            crate::recorder::RecordedLatency {
                samples: counts.iter().sum(),
                histogram: vec![bucket(1_000, counts[0]), bucket(50_000, counts[1])],
                max_ns: 50_000,
                ..Default::default()
            }
        };
        let (quiet, noisy) = (member([1_000, 0]), member([0, 2]));
        assert_eq!(pooled_p99(&[&quiet, &noisy]), Some(1_000));
        assert_eq!(pooled_p99(&[&noisy]), Some(50_000));
        let mut short = member([5, 0]);
        short.samples = 6;
        assert_eq!(
            pooled_p99(&[&quiet, &short]),
            None,
            "an incomplete histogram is not pooled"
        );
    }

    #[test]
    fn a_p99_interval_is_wide_where_few_samples_decide_it() {
        let session = |counts: [u64; 2]| {
            let bucket = |bound: u64, count: u64| {
                serde_json::from_value(serde_json::json!({"upper_bound_ns": bound, "count": count}))
                    .unwrap()
            };
            SessionFile {
                tasks: vec![crate::recorder::SessionTask {
                    class: TaskClass::Game,
                    process_comm: "game".into(),
                    comm: "render".to_owned(),
                    latency: crate::recorder::RecordedLatency {
                        samples: counts.iter().sum(),
                        histogram: vec![bucket(1_000, counts[0]), bucket(50_000, counts[1])],
                        max_ns: 50_000,
                        ..Default::default()
                    },
                    ..Default::default()
                }],
                ..Default::default()
            }
        };
        let interval =
            |counts| p99_interval_ns(&session(counts), TaskClass::Game, "game", "render");
        // One slow sample in 100: the ranks either side of the 99th reach both buckets.
        assert_eq!(interval([99, 1]), Some([1_000, 50_000]));
        // A hundred in 100000: they do not.
        assert_eq!(interval([99_900, 100]), Some([1_000, 1_000]));
        assert_eq!(interval([0, 100]), Some([50_000, 50_000]));
        assert_eq!(interval([0, 0]), None);
    }
}
