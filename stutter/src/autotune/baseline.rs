use std::collections::{BTreeMap, BTreeSet};

use super::experiment::WindowScore;
use crate::{
    ebpf_loader::DropCountersSnapshot,
    metrics::IntervalRecord,
    process_tree::TaskClass,
    scorer::{class_contributes_to_score, score_from_interval_records},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BaselineWindowConfig {
    pub baseline_window_seconds: u64,
    pub min_scored_intervals: usize,
    pub min_scored_samples: u64,
}

impl Default for BaselineWindowConfig {
    fn default() -> Self {
        Self {
            baseline_window_seconds: 30,
            min_scored_intervals: 10,
            min_scored_samples: 100,
        }
    }
}

impl BaselineWindowConfig {
    pub fn baseline_window_ms(&self) -> u64 {
        self.baseline_window_seconds.saturating_mul(1_000)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetIdentitySnapshot {
    pub target_present: bool,
    pub target_root_pid: Option<u32>,
    pub active_target_count: usize,
    pub identities: BTreeSet<TaskIdentityKey>,
}

impl TargetIdentitySnapshot {
    pub fn absent() -> Self {
        Self::default()
    }

    pub fn from_interval_records(target_root_pid: Option<u32>, records: &[IntervalRecord]) -> Self {
        let identities = records
            .iter()
            .filter(|record| record.active)
            .map(TaskIdentityKey::from_interval_record)
            .collect::<BTreeSet<_>>();

        Self {
            target_present: !identities.is_empty(),
            target_root_pid,
            active_target_count: identities.len(),
            identities,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct TaskIdentityKey {
    pub task: u32,
    pub process_pid: Option<u32>,
    /// A reused PID belongs to another process; the start time tells them apart.
    pub process_start_ticks: Option<u64>,
    pub class: TaskClass,
    pub comm: String,
    pub process_comm: String,
}

impl TaskIdentityKey {
    pub fn from_interval_record(record: &IntervalRecord) -> Self {
        Self {
            task: record.task,
            process_pid: record.process_pid,
            process_start_ticks: record.process_start_ticks,
            class: record.class,
            comm: record.comm.clone(),
            process_comm: record.process_comm.clone(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BaselineWindowState {
    config: BaselineWindowConfig,
    started_unix_nanos: Option<u128>,
    first_elapsed_ms: Option<u64>,
    last_elapsed_ms: Option<u64>,
    records: Vec<IntervalRecord>,
    scored_intervals: usize,
    scored_samples: u64,
    scored_tasks: BTreeSet<u32>,
    target_identity: Option<TargetIdentitySnapshot>,
    target_disappeared: bool,
    target_identity_shifted: bool,
    drop_counter_total: u64,
}

impl BaselineWindowState {
    pub fn new(config: BaselineWindowConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub fn config(&self) -> &BaselineWindowConfig {
        &self.config
    }

    pub fn observe_interval(
        &mut self,
        now_unix_nanos: u128,
        elapsed_ms: u64,
        records: &[IntervalRecord],
        drop_counters: &DropCountersSnapshot,
        target_identity: TargetIdentitySnapshot,
    ) -> BaselineWindowStatus {
        if self.started_unix_nanos.is_none() {
            self.started_unix_nanos = Some(now_unix_nanos);
            self.first_elapsed_ms = Some(elapsed_ms);
        }
        self.last_elapsed_ms = Some(elapsed_ms);

        self.drop_counter_total = self
            .drop_counter_total
            .saturating_add(drop_counters.total());

        if !target_identity.target_present {
            self.target_disappeared = true;
        }

        match &self.target_identity {
            None => {
                self.target_identity = Some(target_identity);
            }
            Some(previous) => {
                if target_identity.target_present && previous != &target_identity {
                    self.target_identity_shifted = true;
                }
            }
        }

        let scored_this_interval = records
            .iter()
            .filter(|record| class_contributes_to_score(record.class))
            .collect::<Vec<_>>();

        let interval_samples = scored_this_interval
            .iter()
            .fold(0u64, |sum, record| sum.saturating_add(record.samples));

        if interval_samples > 0 {
            self.scored_intervals = self.scored_intervals.saturating_add(1);
            self.scored_samples = self.scored_samples.saturating_add(interval_samples);
            for record in scored_this_interval {
                self.scored_tasks.insert(record.task);
            }
        }

        self.records.extend(records.iter().cloned());

        self.status(now_unix_nanos)
    }

    pub fn status(&self, now_unix_nanos: u128) -> BaselineWindowStatus {
        let elapsed_window_ms = self.elapsed_window_ms(now_unix_nanos);
        let mut reasons = Vec::new();

        if elapsed_window_ms < self.config.baseline_window_ms() {
            reasons.push(format!(
                "baseline window not complete: elapsed_ms={} required_ms={}",
                elapsed_window_ms,
                self.config.baseline_window_ms()
            ));
        }

        if self.scored_intervals < self.config.min_scored_intervals {
            reasons.push(format!(
                "fewer than min_scored_intervals: scored_intervals={} min_scored_intervals={}",
                self.scored_intervals, self.config.min_scored_intervals
            ));
        }

        if self.scored_samples < self.config.min_scored_samples {
            reasons.push(format!(
                "fewer than min_scored_samples: scored_samples={} min_scored_samples={}",
                self.scored_samples, self.config.min_scored_samples
            ));
        }

        if self.scored_tasks.is_empty() {
            reasons.push("zero scored tasks".to_owned());
        }

        if self.target_identity.is_none() {
            reasons.push("target identity has not been observed".to_owned());
        }

        if self.target_disappeared {
            reasons.push("target disappeared during baseline window".to_owned());
        }

        if self.target_identity_shifted {
            reasons.push("target identity shifted during baseline window".to_owned());
        }

        if self.drop_counter_total > 0 {
            reasons.push(format!(
                "drop counters observed during baseline window: drop_counter_total={}",
                self.drop_counter_total
            ));
        }

        if reasons.is_empty() {
            BaselineWindowStatus::Ready {
                score: self.to_window_score(now_unix_nanos),
            }
        } else {
            BaselineWindowStatus::Collecting {
                elapsed_ms: elapsed_window_ms,
                scored_intervals: self.scored_intervals,
                scored_samples: self.scored_samples,
                scored_task_count: self.scored_tasks.len(),
                drop_counter_total: self.drop_counter_total,
                reasons,
            }
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.config.clone());
    }

    fn elapsed_window_ms(&self, now_unix_nanos: u128) -> u64 {
        match self.started_unix_nanos {
            Some(started_unix_nanos) => now_unix_nanos
                .saturating_sub(started_unix_nanos)
                .checked_div(1_000_000)
                .unwrap_or(0)
                .min(u64::MAX as u128) as u64,
            None => 0,
        }
    }

    fn to_window_score(&self, now_unix_nanos: u128) -> WindowScore {
        WindowScore {
            started_unix_nanos: self.started_unix_nanos.unwrap_or(now_unix_nanos),
            finished_unix_nanos: now_unix_nanos,
            interval_count: self.scored_intervals,
            scored_samples: self.scored_samples,
            scored_task_count: self.scored_tasks.len(),
            score: score_from_interval_records(&self.records),
        }
    }
}

#[derive(Clone, Debug)]
pub enum BaselineWindowStatus {
    Collecting {
        elapsed_ms: u64,
        scored_intervals: usize,
        scored_samples: u64,
        scored_task_count: usize,
        drop_counter_total: u64,
        reasons: Vec<String>,
    },
    Ready {
        score: WindowScore,
    },
}

impl BaselineWindowStatus {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }

    pub fn reasons(&self) -> &[String] {
        match self {
            Self::Collecting { reasons, .. } => reasons,
            Self::Ready { .. } => &[],
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct BaselineWindowAccumulator {
    by_elapsed_ms: BTreeMap<u64, Vec<IntervalRecord>>,
}

impl BaselineWindowAccumulator {
    pub fn push_interval_records(&mut self, records: &[IntervalRecord]) {
        for record in records {
            self.by_elapsed_ms
                .entry(record.elapsed_ms)
                .or_default()
                .push(record.clone());
        }
    }

    pub fn ordered_records(&self) -> Vec<IntervalRecord> {
        self.by_elapsed_ms
            .values()
            .flat_map(|records| records.iter().cloned())
            .collect()
    }
}

#[cfg(test)]
#[path = "baseline_tests.rs"]
mod tests;
