use serde::{Deserialize, Serialize};

use crate::{
    autotune::state::SituationKind, metrics::IntervalRecord,
    process::explicit_target::class_for_explicit_target, process_tree::TaskClass,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct StutterScore {
    pub total: u64,
    pub over_1ms: u64,
    pub over_2ms: u64,
    pub over_5ms: u64,
    pub max_latency_ns: u64,
    pub frame_max_ms: f64,
    pub frame_p99_ms: f64,
    pub frame_over_16ms: u64,
    pub frame_over_33ms: u64,
    pub frame_over_50ms: u64,
}

pub fn class_contributes_to_score(class: TaskClass) -> bool {
    matches!(
        class,
        TaskClass::Game
            | TaskClass::GameHelper
            | TaskClass::WineServer
            | TaskClass::GameScope
            | TaskClass::GameRenderThread
            | TaskClass::GameWorkerThread
    )
}

pub fn class_contributes_to_score_for_situation(
    class: TaskClass,
    situation: SituationKind,
) -> bool {
    match situation {
        SituationKind::GameFocused
        | SituationKind::GameCpuSchedulerPressure
        | SituationKind::GameGpuBound => class_contributes_to_score(class),

        SituationKind::CompositorPressure => matches!(class, TaskClass::Compositor),

        SituationKind::CompileLoad
        | SituationKind::CompileCpuBound
        | SituationKind::CompileLinkerPressure
        | SituationKind::BrowserFocused
        | SituationKind::BrowserCpuPressure
        | SituationKind::BrowserGpuVideo
        | SituationKind::BrowserIoPressure => {
            !matches!(class, TaskClass::Service | TaskClass::Unknown)
        }

        _ => class_contributes_to_score(class),
    }
}

pub fn score_from_interval_records_for_situation(
    records: &[IntervalRecord],
    situation: SituationKind,
) -> StutterScore {
    let mut score = StutterScore::default();

    for record in records
        .iter()
        .filter(|record| class_contributes_to_score_for_situation(record.class, situation))
    {
        score.over_1ms = score.over_1ms.saturating_add(record.over_1ms);
        score.over_2ms = score.over_2ms.saturating_add(record.over_2ms);
        score.over_5ms = score.over_5ms.saturating_add(record.over_5ms);
        score.max_latency_ns = score.max_latency_ns.max(record.max_ns);
    }

    score.total = score.scheduler_total();

    score
}

impl StutterScore {
    /// The weighted scheduler-latency counts alone. `total` adds raw slow-frame counts, which grow with the number of
    /// frames a run rendered, so runs are compared by this and by slow-frame rates.
    pub fn scheduler_total(&self) -> u64 {
        self.over_5ms
            .saturating_mul(100)
            .saturating_add(self.over_2ms.saturating_mul(20))
            .saturating_add(self.over_1ms)
    }
}

pub fn score_from_interval_records(records: &[IntervalRecord]) -> StutterScore {
    score_from_interval_records_for_situation(records, SituationKind::GameFocused)
}

pub fn score_from_interval_records_and_frames(
    records: &[IntervalRecord],
    frames: &[crate::recorder::FrameEvent],
) -> StutterScore {
    let mut score = score_from_interval_records(records);
    let (frame_max, frame_p99) = calculate_frame_metrics(frames);
    score.frame_max_ms = frame_max;
    score.frame_p99_ms = frame_p99;

    for frame in frames {
        if frame.frametime_ms > 16.6 {
            score.frame_over_16ms = score.frame_over_16ms.saturating_add(1);
        }
        if frame.frametime_ms > 33.3 {
            score.frame_over_33ms = score.frame_over_33ms.saturating_add(1);
        }
        if frame.frametime_ms > 50.0 {
            score.frame_over_50ms = score.frame_over_50ms.saturating_add(1);
        }
    }

    score.total = score
        .total
        .saturating_add(score.frame_over_50ms.saturating_mul(100))
        .saturating_add(score.frame_over_33ms.saturating_mul(20))
        .saturating_add(score.frame_over_16ms);

    score
}

pub fn calculate_frame_metrics(frames: &[crate::recorder::FrameEvent]) -> (f64, f64) {
    let max = frame_time_percentile_ms(frames, 1.0).unwrap_or(0.0);
    let p99 = frame_time_percentile_ms(frames, 0.99).unwrap_or(0.0);
    (max, p99)
}

/// Nearest-rank percentile of finite frame times (`fraction` in `0..=1`; `1.0` is the
/// maximum). `None` when there are no finite frames, so callers never invent a zero.
pub fn frame_time_percentile_ms(
    frames: &[crate::recorder::FrameEvent],
    fraction: f64,
) -> Option<f64> {
    let mut times: Vec<f64> = frames
        .iter()
        .map(|f| f.frametime_ms)
        .filter(|value| value.is_finite())
        .collect();
    if times.is_empty() {
        return None;
    }
    times.sort_by(|a, b| a.total_cmp(b));
    let index = ((times.len() as f64 * fraction).ceil() as usize)
        .saturating_sub(1)
        .min(times.len() - 1);
    Some(times[index])
}

/// Reclassifies the generic-class tasks of explicitly named processes as the target, so a named
/// workload that is not a known game still counts. Specialised classes and unrelated processes
/// are unchanged, and with no named process the records are returned as recorded.
pub fn records_for_explicit_targets(
    records: &[IntervalRecord],
    explicit_pids: &[u32],
) -> Vec<IntervalRecord> {
    records
        .iter()
        .cloned()
        .map(|mut record| {
            let named = record
                .process_pid
                .is_some_and(|pid| explicit_pids.contains(&pid));
            record.class = class_for_explicit_target(record.class, named);
            record
        })
        .collect()
}

pub fn score_from_interval_records_for_explicit_targets(
    records: &[IntervalRecord],
    explicit_pids: &[u32],
) -> StutterScore {
    score_from_interval_records(&records_for_explicit_targets(records, explicit_pids))
}

pub fn score_from_interval_records_and_frames_for_explicit_targets(
    records: &[IntervalRecord],
    frames: &[crate::recorder::FrameEvent],
    explicit_pids: &[u32],
) -> StutterScore {
    score_from_interval_records_and_frames(
        &records_for_explicit_targets(records, explicit_pids),
        frames,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn interval_record_for_class(
        class: TaskClass,
        over_1ms: u64,
        over_2ms: u64,
        over_5ms: u64,
        max_ns: u64,
    ) -> IntervalRecord {
        IntervalRecord {
            scheduler_span: None,
            scheduler_timing: None,
            elapsed_ms: 0,
            task: 1,
            active: true,
            class,
            comm: format!("{class:?}"),
            process_pid: Some(1),
            process_start_ticks: None,
            process_comm: format!("{class:?}"),
            samples: 1,
            stored_samples: 1,
            truncated_samples: 0,
            min_ns: 0,
            avg_ns: 0,
            p95_ns: 0,
            p99_ns: 0,
            max_ns,
            over_1ms,
            over_2ms,
            over_5ms,
            busiest_cpu: None,
            busiest_cpu_samples: 0,
            worst_cpu: None,
            worst_cpu_max_ns: 0,
            spikiest_cpu: None,
            spikiest_cpu_spikes: 0,
            cpu_psi_some: 0.0,
            mem_psi_some: 0.0,
            mem_psi_full: 0.0,
            mem_psi_delta_us: 0,
            mem_psi_spike: false,
            psi_read: true,
            cpu_psi_read: true,
            io_psi_read: true,
            swapped_pages: None,
            io_psi_some: 0.0,
            io_psi_full: 0.0,
            major_faults: 0,
            minor_faults: 0,
            percentile_scope: "all".to_owned(),
            histogram: Vec::new(),
            drop_counters: crate::ebpf_loader::DropCountersSnapshot::default(),
            cpu_perf: None,
        }
    }

    #[test]
    fn weights_threshold_counters() {
        let record = IntervalRecord {
            scheduler_span: None,
            scheduler_timing: None,
            elapsed_ms: 0,
            task: 1,
            active: true,
            class: TaskClass::Game,
            comm: "game".into(),
            process_pid: Some(1),
            process_start_ticks: None,
            process_comm: "game".into(),
            samples: 1,
            stored_samples: 1,
            truncated_samples: 0,
            min_ns: 0,
            avg_ns: 0,
            p95_ns: 0,
            p99_ns: 0,
            max_ns: 7_000_000,
            over_1ms: 3,
            over_2ms: 2,
            over_5ms: 1,
            busiest_cpu: None,
            busiest_cpu_samples: 0,
            worst_cpu: None,
            worst_cpu_max_ns: 0,
            spikiest_cpu: None,
            spikiest_cpu_spikes: 0,
            cpu_psi_some: 0.0,
            mem_psi_some: 0.0,
            mem_psi_full: 0.0,
            mem_psi_delta_us: 0,
            mem_psi_spike: false,
            psi_read: true,
            cpu_psi_read: true,
            io_psi_read: true,
            swapped_pages: None,
            io_psi_some: 0.0,
            io_psi_full: 0.0,
            major_faults: 0,
            minor_faults: 0,
            percentile_scope: "all".to_owned(),
            histogram: Vec::new(),
            drop_counters: crate::ebpf_loader::DropCountersSnapshot::default(),
            cpu_perf: None,
        };

        let score = score_from_interval_records(&[record]);
        assert_eq!(score.total, 143);
        assert_eq!(score.max_latency_ns, 7_000_000);
    }

    #[test]
    fn situation_game_scoring_preserves_legacy_classes() {
        assert!(class_contributes_to_score_for_situation(
            TaskClass::Game,
            SituationKind::GameFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::GameHelper,
            SituationKind::GameFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::WineServer,
            SituationKind::GameFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::GameScope,
            SituationKind::GameFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::GameRenderThread,
            SituationKind::GameFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::GameWorkerThread,
            SituationKind::GameFocused
        ));
        assert!(!class_contributes_to_score_for_situation(
            TaskClass::Compositor,
            SituationKind::GameFocused
        ));

        let records = [
            interval_record_for_class(TaskClass::Game, 1, 1, 1, 5_000_000),
            interval_record_for_class(TaskClass::GameRenderThread, 2, 0, 0, 2_000_000),
            interval_record_for_class(TaskClass::Compositor, 50, 50, 50, 50_000_000),
        ];

        assert_eq!(
            score_from_interval_records(&records),
            score_from_interval_records_for_situation(&records, SituationKind::GameFocused)
        );
        assert_eq!(score_from_interval_records(&records).total, 123);
        assert_eq!(
            score_from_interval_records_for_situation(&records, SituationKind::GameFocused)
                .max_latency_ns,
            5_000_000
        );
    }

    #[test]
    fn situation_compositor_scoring_only_counts_compositor() {
        let records = [
            interval_record_for_class(TaskClass::Compositor, 3, 2, 1, 9_000_000),
            interval_record_for_class(TaskClass::Game, 10, 10, 10, 10_000_000),
            interval_record_for_class(TaskClass::Service, 20, 20, 20, 20_000_000),
        ];

        let score =
            score_from_interval_records_for_situation(&records, SituationKind::CompositorPressure);

        assert_eq!(score.over_1ms, 3);
        assert_eq!(score.over_2ms, 2);
        assert_eq!(score.over_5ms, 1);
        assert_eq!(score.total, 143);
        assert_eq!(score.max_latency_ns, 9_000_000);
    }

    #[test]
    fn situation_compile_and_browser_score_active_targets_except_obvious_services() {
        let records = [
            interval_record_for_class(TaskClass::Game, 1, 0, 0, 1_000_000),
            interval_record_for_class(TaskClass::Compositor, 2, 1, 0, 2_000_000),
            interval_record_for_class(TaskClass::Helper, 3, 1, 1, 8_000_000),
            interval_record_for_class(TaskClass::Service, 100, 100, 100, 100_000_000),
            interval_record_for_class(TaskClass::Unknown, 200, 200, 200, 200_000_000),
        ];

        let compile_score =
            score_from_interval_records_for_situation(&records, SituationKind::CompileLoad);
        let browser_score =
            score_from_interval_records_for_situation(&records, SituationKind::BrowserFocused);

        assert_eq!(compile_score.over_1ms, 6);
        assert_eq!(compile_score.over_2ms, 2);
        assert_eq!(compile_score.over_5ms, 1);
        assert_eq!(compile_score.total, 146);
        assert_eq!(compile_score.max_latency_ns, 8_000_000);

        assert_eq!(browser_score, compile_score);

        assert!(!class_contributes_to_score_for_situation(
            TaskClass::Service,
            SituationKind::CompileLoad
        ));
        assert!(!class_contributes_to_score_for_situation(
            TaskClass::Unknown,
            SituationKind::BrowserFocused
        ));
        assert!(class_contributes_to_score_for_situation(
            TaskClass::Helper,
            SituationKind::CompileLinkerPressure
        ));
    }

    #[test]
    fn situation_fallback_uses_legacy_game_scoring() {
        let records = [
            interval_record_for_class(TaskClass::GameScope, 1, 1, 0, 4_000_000),
            interval_record_for_class(TaskClass::Compositor, 20, 20, 20, 20_000_000),
        ];

        let unknown_score =
            score_from_interval_records_for_situation(&records, SituationKind::Unknown);
        let legacy_score = score_from_interval_records(&records);

        assert_eq!(unknown_score, legacy_score);
        assert_eq!(unknown_score.total, 21);
        assert_eq!(unknown_score.max_latency_ns, 4_000_000);
    }

    #[test]
    fn frame_metrics_contribute_to_total_score() {
        let frames = [
            crate::recorder::FrameEvent {
                elapsed_ms: 1_000,
                frametime_ms: 16.6,
            },
            crate::recorder::FrameEvent {
                elapsed_ms: 1_016,
                frametime_ms: 55.0,
            },
        ];

        let score = score_from_interval_records_and_frames(&[], &frames);

        assert_eq!(score.total, 121);
        // The same frames add nothing to what runs of different frame counts are compared by.
        assert_eq!(score.scheduler_total(), 0);
        assert_eq!(score.frame_max_ms, 55.0);
        assert_eq!(score.frame_p99_ms, 55.0);
    }

    #[test]
    fn frame_metrics_ignore_non_finite_values() {
        let frames = [
            crate::recorder::FrameEvent {
                elapsed_ms: 1_000,
                frametime_ms: f64::NAN,
            },
            crate::recorder::FrameEvent {
                elapsed_ms: 1_016,
                frametime_ms: 24.0,
            },
            crate::recorder::FrameEvent {
                elapsed_ms: 1_032,
                frametime_ms: f64::INFINITY,
            },
        ];

        assert_eq!(calculate_frame_metrics(&frames), (24.0, 24.0));
    }

    #[test]
    fn frame_time_percentile_is_nearest_rank_and_none_without_finite_frames() {
        let frame = |frametime_ms| crate::recorder::FrameEvent {
            elapsed_ms: 0,
            frametime_ms,
        };
        assert_eq!(frame_time_percentile_ms(&[], 0.99), None);
        assert_eq!(frame_time_percentile_ms(&[frame(f64::NAN)], 0.99), None);
        let frames = (1..=1000).map(|i| frame(i as f64)).collect::<Vec<_>>();
        assert_eq!(frame_time_percentile_ms(&frames, 0.99), Some(990.0));
        assert_eq!(frame_time_percentile_ms(&frames, 0.999), Some(999.0));
        assert_eq!(frame_time_percentile_ms(&frames, 1.0), Some(1000.0));
    }

    #[test]
    fn score_includes_game_helpers() {
        let mut record = IntervalRecord {
            scheduler_span: None,
            scheduler_timing: None,
            elapsed_ms: 0,
            task: 1,
            active: true,
            class: TaskClass::GameHelper,
            comm: "dxvk-worker".into(),
            process_pid: Some(1),
            process_start_ticks: None,
            process_comm: "game".into(),
            samples: 1,
            stored_samples: 1,
            truncated_samples: 0,
            min_ns: 0,
            avg_ns: 0,
            p95_ns: 0,
            p99_ns: 0,
            max_ns: 2_000_000,
            over_1ms: 1,
            over_2ms: 1,
            over_5ms: 0,
            busiest_cpu: None,
            busiest_cpu_samples: 0,
            worst_cpu: None,
            worst_cpu_max_ns: 0,
            spikiest_cpu: None,
            spikiest_cpu_spikes: 0,
            cpu_psi_some: 0.0,
            mem_psi_some: 0.0,
            mem_psi_full: 0.0,
            mem_psi_delta_us: 0,
            mem_psi_spike: false,
            psi_read: true,
            cpu_psi_read: true,
            io_psi_read: true,
            swapped_pages: None,
            io_psi_some: 0.0,
            io_psi_full: 0.0,
            major_faults: 0,
            minor_faults: 0,
            percentile_scope: "all".to_owned(),
            histogram: Vec::new(),
            drop_counters: crate::ebpf_loader::DropCountersSnapshot::default(),
            cpu_perf: None,
        };

        assert_eq!(score_from_interval_records(&[record.clone()]).total, 21);

        record.class = TaskClass::Compositor;
        assert_eq!(score_from_interval_records(&[record]).total, 0);
    }
}

#[cfg(test)]
mod explicit_target_tests {
    use super::*;

    fn record(pid: u32, class: TaskClass, over_5ms: u64) -> IntervalRecord {
        IntervalRecord {
            elapsed_ms: 0,
            task: 1,
            active: true,
            class,
            comm: String::new(),
            process_pid: Some(pid),
            process_comm: String::new(),
            samples: 1,
            stored_samples: 1,
            truncated_samples: 0,
            min_ns: 0,
            avg_ns: 0,
            p95_ns: 0,
            p99_ns: 0,
            max_ns: 6_000_000,
            over_1ms: 0,
            over_2ms: 0,
            over_5ms,
            busiest_cpu: None,
            busiest_cpu_samples: 0,
            worst_cpu: None,
            worst_cpu_max_ns: 0,
            ..IntervalRecord::default()
        }
    }

    #[test]
    fn a_generic_task_of_the_named_process_counts_as_the_target() {
        let records = [record(10, TaskClass::Service, 2)];
        assert_eq!(score_from_interval_records(&records).total, 0);
        assert_eq!(
            score_from_interval_records_for_explicit_targets(&records, &[10]).total,
            200
        );
    }

    #[test]
    fn specialised_classes_and_other_processes_are_unchanged() {
        let records = [
            record(10, TaskClass::Compositor, 3),
            record(11, TaskClass::Service, 4),
        ];
        assert_eq!(
            score_from_interval_records_for_explicit_targets(&records, &[10]),
            score_from_interval_records(&records)
        );
    }

    #[test]
    fn without_a_named_target_the_historical_score_is_unchanged() {
        let records = [
            record(10, TaskClass::Service, 2),
            record(11, TaskClass::Game, 1),
        ];
        assert_eq!(
            score_from_interval_records_for_explicit_targets(&records, &[]),
            score_from_interval_records(&records)
        );
    }
}
