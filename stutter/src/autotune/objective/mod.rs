mod browser_interactivity;
mod common;
mod compile_throughput;
mod relative_change;
pub use compile_throughput::{
    CompileChange, MINIMUM_CHANGE_PERCENT as COMPILE_MINIMUM_CHANGE_PERCENT,
    classify_change as classify_compile_change,
};
pub use relative_change::{RelativeChange, classify_relative_change};
pub(crate) mod contract;
pub(crate) mod decision;
mod descriptor;
mod evidence;
pub use descriptor::{ObjectiveDescriptor, ObjectiveFallbackPolicy, ObjectiveMaturity};
pub use evidence::ObjectiveEvidence;
pub use game_runnable_latency::{
    BELOW_RESOLUTION, DEFAULT_MAX_REGRESSION_PERCENT, DEFAULT_MIN_IMPROVEMENT_PERCENT,
    MINIMUM_RUNNABLE_SAMPLES, RunnableSummary, RunnableThresholds, WITHIN_THRESHOLDS,
    decide_runnable,
};
pub use runnable_signal::runnable_signals_for_target;

/// Why the direct runnable-latency signal is unusable for the objective, if it is.
/// Why the baseline window cannot yet support the objective's decision, when the objective needs a
/// direct population (a measured runnable-latency histogram with enough samples). An experiment
/// started on such a baseline could never conclude, so planning waits instead.
pub fn baseline_unavailable_reason(
    kind: ObjectiveKind,
    signals: &ObjectiveSignals,
) -> Option<String> {
    match kind {
        ObjectiveKind::GameRunnableLatency => game_runnable_unavailable_reason(signals),
        _ => None,
    }
}

pub fn game_runnable_unavailable_reason(signals: &ObjectiveSignals) -> Option<String> {
    game_runnable_latency::unavailable_reason(signals)
}
mod desktop_interactivity;
mod frame_log;
pub mod source;
pub use frame_log::{FrameLogStats, frame_log_stats};
mod game_frame_pacing;
pub use game_frame_pacing::{
    MINIMUM_CHANGE_PERCENT as FRAME_MINIMUM_CHANGE_PERCENT,
    MINIMUM_SAMPLES as FRAME_MINIMUM_SAMPLES,
};
mod game_runnable_latency;
mod io_latency;
mod irq_overlap;
mod overlap;
pub mod runnable_replay;
pub(crate) mod runnable_signal;
mod stutter_score;
mod thermal;

use serde::{Deserialize, Serialize};

use crate::autotune::{
    comparison::{
        ExperimentComparisonInput, ExperimentDataQuality, ExperimentResult, compare_experiment,
    },
    experiment::WindowScore,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveKind {
    #[default]
    StutterScore,
    GameFramePacing,
    GameRunnableLatency,
    DesktopInteractivity,
    BrowserInteractivity,
    CompileThroughputWithForegroundProtection,
    IoLatency,
    IrqOverlapReduction,
    ThermalRecovery,
}

#[derive(Clone, Debug)]
pub struct ObjectiveComparisonInput<'a> {
    pub objective: ObjectiveKind,
    pub baseline: &'a WindowScore,
    pub candidate: &'a WindowScore,
    pub baseline_signals: &'a ObjectiveSignals,
    pub candidate_signals: &'a ObjectiveSignals,
    pub data_quality: ExperimentDataQuality,
    pub target_disappeared: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveSignalQuality {
    Direct,
    Derived,
    Approximate,
    #[default]
    Missing,
}

impl ObjectiveSignalQuality {
    pub fn is_missing(self) -> bool {
        self == Self::Missing
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Derived => "derived",
            Self::Approximate => "approximate",
            Self::Missing => "missing",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ObjectiveSignalQualitySnapshot {
    pub block_io_overlap: ObjectiveSignalQuality,
    pub irq_overlap: ObjectiveSignalQuality,
    pub thermal: ObjectiveSignalQuality,
    pub cpu_power: ObjectiveSignalQuality,
    pub gpu_power: ObjectiveSignalQuality,
    pub gpu_active_render_node: ObjectiveSignalQuality,
    pub memory_pressure: ObjectiveSignalQuality,
    pub swap_activity: ObjectiveSignalQuality,
    pub dirty_writeback: ObjectiveSignalQuality,
    pub frame_pacing: ObjectiveSignalQuality,
    pub foreground_latency: ObjectiveSignalQuality,
    #[serde(default)]
    pub runnable_latency: ObjectiveSignalQuality,
    #[serde(default)]
    pub compile_throughput: ObjectiveSignalQuality,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct ObjectiveSignals {
    pub block_io_overlap_count: Option<u64>,
    pub block_io_worst_latency_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_io_overlap_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_io_overlap_trust: Option<String>,
    pub irq_overlap_count: Option<u64>,
    pub irq_worst_overlap_ns: Option<u64>,
    pub irq_hot_irq: Option<u32>,
    pub irq_hot_cpu: Option<u32>,
    /// All the time the hot IRQ's handlers took over the window, not its single longest run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_hot_total_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_overlap_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub irq_overlap_trust: Option<String>,
    pub thermal_degraded: Option<bool>,
    pub thermal_throttle_count: Option<u64>,
    pub cpu_power_limited: Option<bool>,
    pub cpu_power_limited_cpu: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_power_limit_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_power_limited_policy: Option<String>,
    pub gpu_power_limited: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_power_limit_reason: Option<String>,
    pub gpu_busy_percent: Option<u32>,
    pub gpu_clock_mhz: Option<u32>,
    pub gpu_temp_millidegrees: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_drm_card: Option<String>,
    pub gpu_active_render_node: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_focus_confidence: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_focus_source: Option<String>,
    pub memory_pressure_some_avg10_percent: Option<f32>,
    pub swap_activity_events: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_stall_spike_count: Option<u64>,
    pub dirty_writeback_events: Option<u64>,
    pub frame_p99_ms: Option<f64>,
    /// Valid frames behind `frame_p99_ms` in this window, when a frame source supplied them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_samples: Option<u64>,
    pub foreground_over_5ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_p50_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_p95_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_p99_ns: Option<u64>,
    /// The lower bound of the 99th percentile. A record without it predates bounded percentiles and is not comparable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_p99_floor_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_p999_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_max_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_over_1ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_over_2ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_over_5ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_samples: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_latency_unavailable_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_target_root_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runnable_target_starttime_ticks: Option<u64>,
    #[serde(
        default,
        alias = "compile_progress_intervals",
        skip_serializing_if = "Option::is_none"
    )]
    pub compile_activity_intervals: Option<u64>,
    #[serde(
        default,
        alias = "compile_progress_samples",
        skip_serializing_if = "Option::is_none"
    )]
    pub compile_activity_samples: Option<u64>,
    #[serde(
        default,
        alias = "compile_progress_source",
        skip_serializing_if = "Option::is_none"
    )]
    pub compile_activity_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_fixed_work: Option<crate::workload_progress::FixedWorkMeasurement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compile_fixed_work_unavailable_reason: Option<String>,
    #[serde(default)]
    pub signal_quality: ObjectiveSignalQualitySnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompileThroughputSignal {
    pub progress_intervals: Option<u64>,
    pub progress_samples: Option<u64>,
    pub quality: ObjectiveSignalQuality,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_work_elapsed_ns: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workload_identity: Option<crate::workload_progress::FixedWorkIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degraded_reason: Option<String>,
}

impl CompileThroughputSignal {
    pub fn direct_progress(&self) -> Option<(u64, u64)> {
        // Retained for source compatibility. Historical activity counts never
        // establish direct throughput, even when old artifacts label them Direct.
        None
    }
}

impl ObjectiveSignals {
    pub fn has_block_io_signal(&self) -> bool {
        self.block_io_overlap_count.is_some() && self.block_io_worst_latency_ns.is_some()
    }

    pub fn has_irq_signal(&self) -> bool {
        self.irq_overlap_count.is_some() && self.irq_worst_overlap_ns.is_some()
    }

    pub fn has_thermal_signal(&self) -> bool {
        self.thermal_degraded.is_some() && self.thermal_throttle_count.is_some()
    }

    pub fn compile_throughput_signal(&self) -> CompileThroughputSignal {
        let work = compile_throughput::measurement(self);
        CompileThroughputSignal {
            progress_intervals: self.compile_activity_intervals,
            progress_samples: self.compile_activity_samples,
            quality: if work.is_ok() {
                ObjectiveSignalQuality::Direct
            } else {
                ObjectiveSignalQuality::Missing
            },
            fixed_work_elapsed_ns: work.as_ref().ok().map(|work| work.complete.elapsed_ns),
            execution_id: work
                .as_ref()
                .ok()
                .map(|work| work.start.execution_id.clone()),
            workload_identity: work.as_ref().ok().map(|work| work.start.identity.clone()),
            degraded_reason: work.err(),
        }
    }

    pub fn missing_required_signals_for(&self, objective: ObjectiveKind) -> Vec<&'static str> {
        let mut missing = Vec::new();

        match objective {
            ObjectiveKind::IoLatency => {
                if self.block_io_overlap_count.is_none() {
                    missing.push("block_io_overlap_count");
                }
                if self.block_io_worst_latency_ns.is_none() {
                    missing.push("block_io_worst_latency_ns");
                }
            }
            ObjectiveKind::IrqOverlapReduction => {
                if self.irq_overlap_count.is_none() {
                    missing.push("irq_overlap_count");
                }
                if self.irq_worst_overlap_ns.is_none() {
                    missing.push("irq_worst_overlap_ns");
                }
            }
            ObjectiveKind::ThermalRecovery => {
                if self.thermal_degraded.is_none() {
                    missing.push("thermal_degraded");
                }
                if self.thermal_throttle_count.is_none() {
                    missing.push("thermal_throttle_count");
                }
            }
            _ => {}
        }

        missing
    }

    pub fn from_window_score(score: &WindowScore) -> Self {
        Self {
            frame_p99_ms: Some(score.score.frame_p99_ms),
            foreground_over_5ms: Some(score.score.over_5ms),
            signal_quality: ObjectiveSignalQualitySnapshot {
                frame_pacing: ObjectiveSignalQuality::Derived,
                foreground_latency: ObjectiveSignalQuality::Derived,
                ..ObjectiveSignalQualitySnapshot::default()
            },
            ..Self::default()
        }
    }
}

pub fn compare_for_objective(input: ObjectiveComparisonInput<'_>) -> ExperimentResult {
    explain_for_objective(input).experiment_result()
}

pub fn explain_for_objective(input: ObjectiveComparisonInput<'_>) -> decision::ObjectiveDecision {
    let generic_score_result = compare_experiment(ExperimentComparisonInput {
        baseline: input.baseline,
        candidate: input.candidate,
        data_quality: input.data_quality,
        target_disappeared: input.target_disappeared,
    });

    let result = common::no_improvement_without_frames(
        &input,
        compare_result_for_objective(input.clone(), generic_score_result.clone()),
    );
    decision::ObjectiveDecision::from_comparison(&input, &generic_score_result, result)
}

fn compare_result_for_objective(
    input: ObjectiveComparisonInput<'_>,
    generic_score_result: ExperimentResult,
) -> ExperimentResult {
    if let Some(result) = common::reject_invalid_or_low_quality(&input, &generic_score_result) {
        return result;
    }

    if let Some(result) = common::missing_objective_signals(&input) {
        return result;
    }

    if let Some(result) = common::reject_if_power_or_thermal_regressed(&input) {
        return result;
    }

    if let Some(what) = common::guard_signal_without_baseline(&input) {
        return ExperimentResult::Inconclusive {
            reason: format!(
                "the candidate shows {what} but the baseline could not say whether it already did"
            ),
        };
    }

    match input.objective {
        ObjectiveKind::StutterScore => stutter_score::compare(generic_score_result),
        ObjectiveKind::GameFramePacing => game_frame_pacing::compare(input, generic_score_result),
        ObjectiveKind::GameRunnableLatency => {
            game_runnable_latency::compare(input, generic_score_result)
        }
        ObjectiveKind::DesktopInteractivity => {
            desktop_interactivity::compare(input, generic_score_result)
        }
        ObjectiveKind::BrowserInteractivity => {
            browser_interactivity::compare(input, generic_score_result)
        }
        ObjectiveKind::CompileThroughputWithForegroundProtection => {
            compile_throughput::compare(input, generic_score_result)
        }
        ObjectiveKind::IoLatency => io_latency::compare(input, generic_score_result),
        ObjectiveKind::IrqOverlapReduction => irq_overlap::compare(input, generic_score_result),
        ObjectiveKind::ThermalRecovery => thermal::compare(input, generic_score_result),
    }
}

#[cfg(test)]
mod tests;
