use super::*;
use crate::metrics::IntervalRecord;

fn record(elapsed_ms: u64, task: u32, samples: u64, class: TaskClass) -> IntervalRecord {
    IntervalRecord {
        scheduler_span: None,
        scheduler_timing: None,
        elapsed_ms,
        task,
        active: true,
        class,
        comm: format!("task-{task}"),
        process_pid: Some(42),
        process_start_ticks: None,
        process_comm: "Game.exe".into(),
        samples,
        stored_samples: samples,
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
        major_faults: 0,
        minor_faults: 0,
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
        percentile_scope: "all".to_owned(),
        histogram: Vec::new(),
        drop_counters: DropCountersSnapshot::default(),
        cpu_perf: None,
    }
}

fn identity(records: &[IntervalRecord]) -> TargetIdentitySnapshot {
    TargetIdentitySnapshot::from_interval_records(Some(42), records)
}

fn config() -> BaselineWindowConfig {
    BaselineWindowConfig {
        baseline_window_seconds: 30,
        min_scored_intervals: 10,
        min_scored_samples: 100,
    }
}

#[test]
fn baseline_window_waits_for_duration_min_intervals_and_min_samples() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..9 {
        let elapsed_ms = (idx + 1) * 1_000;
        let records = vec![record(elapsed_ms, 7, 10, TaskClass::Game)];
        let status = state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            identity(&records),
        );
        assert!(!status.is_ready());
    }

    let records = vec![record(30_000, 7, 10, TaskClass::Game)];
    let status = state.observe_interval(
        31_000_000_000,
        30_000,
        &records,
        &DropCountersSnapshot::default(),
        identity(&records),
    );

    match status {
        BaselineWindowStatus::Ready { score } => {
            assert_eq!(score.interval_count, 10);
            assert_eq!(score.scored_samples, 100);
            assert_eq!(score.scored_task_count, 1);
            assert_eq!(score.score.total, 1_430);
        }
        other => panic!("expected ready baseline window, got {other:?}"),
    }
}

#[test]
fn baseline_window_rejects_too_few_intervals() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..5 {
        let elapsed_ms = (idx + 1) * 6_000;
        let records = vec![record(elapsed_ms, 7, 20, TaskClass::Game)];
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            identity(&records),
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason.contains("fewer than min_scored_intervals"))
    );
}

#[test]
fn baseline_window_rejects_too_few_samples() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..10 {
        let elapsed_ms = (idx + 1) * 3_000;
        let records = vec![record(elapsed_ms, 7, 5, TaskClass::Game)];
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            identity(&records),
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason.contains("fewer than min_scored_samples"))
    );
}

#[test]
fn baseline_window_requires_target_present_for_whole_window() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..10 {
        let elapsed_ms = (idx + 1) * 3_000;
        let records = vec![record(elapsed_ms, 7, 10, TaskClass::Game)];
        let target_identity = if idx == 3 {
            TargetIdentitySnapshot::absent()
        } else {
            identity(&records)
        };
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            target_identity,
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason == "target disappeared during baseline window")
    );
}

#[test]
fn baseline_window_requires_zero_drop_counters() {
    let mut state = BaselineWindowState::new(config());
    let drop_counters = DropCountersSnapshot {
        unreadable_counters: 0,
        load_generation: 0,
        wakeup_data_insert_failed: 1,
        wakeup_data_stale_entries: 0,
        wakeup_data_replaced_entries: 0,
        wakeup_data_consumed_read_failed: 0,
        ringbuf_reserve_failed: 0,
        irq_start_times_insert_failed: 0,
        block_start_insert_failed: 0,
        block_fallback_key_collisions: 0,
        cpu_accounting_untracked: 0,
        block_zero_keys: 0,
        drm_fence_missing_start: 0,
        kms_flip_start_insert_failed: 0,
        drm_fence_insert_failed: 0,
        process_lifecycle_insert_failed: 0,
        drm_fence_ambiguous_waiter: 0,
        consumer_lost_intervals: 0,
        consumer_lost_frames: 0,
    };

    for idx in 0..10 {
        let elapsed_ms = (idx + 1) * 3_000;
        let records = vec![record(elapsed_ms, 7, 10, TaskClass::Game)];
        let counters = if idx == 4 {
            &drop_counters
        } else {
            &DropCountersSnapshot::default()
        };
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            counters,
            identity(&records),
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason.contains("drop counters observed"))
    );
}

#[test]
fn baseline_window_requires_target_identity_stable() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..10 {
        let elapsed_ms = (idx + 1) * 3_000;
        let task = if idx == 8 { 8 } else { 7 };
        let records = vec![record(elapsed_ms, task, 10, TaskClass::Game)];
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            identity(&records),
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason == "target identity shifted during baseline window")
    );
}

#[test]
fn a_reused_pid_with_a_later_start_time_is_a_different_target_identity() {
    let at = |start: u64| {
        let mut one = record(3_000, 7, 10, TaskClass::Game);
        one.process_start_ticks = Some(start);
        identity(&[one])
    };
    assert_eq!(at(100), at(100));
    assert_ne!(at(100), at(900));
}

#[test]
fn baseline_window_ignores_unscored_classes_for_minimums() {
    let mut state = BaselineWindowState::new(config());

    for idx in 0..10 {
        let elapsed_ms = (idx + 1) * 3_000;
        let records = vec![record(elapsed_ms, 7, 100, TaskClass::Compositor)];
        state.observe_interval(
            (elapsed_ms as u128) * 1_000_000,
            elapsed_ms,
            &records,
            &DropCountersSnapshot::default(),
            identity(&records),
        );
    }

    let status = state.status(30_000_000_000);

    assert!(!status.is_ready());
    assert!(
        status
            .reasons()
            .iter()
            .any(|reason| reason == "zero scored tasks")
    );
}

#[test]
fn baseline_window_config_defaults_match_policy() {
    let config = BaselineWindowConfig::default();

    assert_eq!(config.baseline_window_seconds, 30);
    assert_eq!(config.baseline_window_ms(), 30_000);
    assert_eq!(config.min_scored_intervals, 10);
    assert_eq!(config.min_scored_samples, 100);
}

#[test]
fn baseline_window_progress_reset_and_accumulator_are_observable() {
    let mut state = BaselineWindowState::new(config());
    assert_eq!(state.config().baseline_window_ms(), 30_000);

    let drop_counters = DropCountersSnapshot {
        unreadable_counters: 0,
        load_generation: 0,
        wakeup_data_insert_failed: 2,
        wakeup_data_stale_entries: 0,
        wakeup_data_replaced_entries: 0,
        wakeup_data_consumed_read_failed: 0,
        ringbuf_reserve_failed: 0,
        irq_start_times_insert_failed: 0,
        block_start_insert_failed: 0,
        block_fallback_key_collisions: 0,
        cpu_accounting_untracked: 0,
        block_zero_keys: 0,
        drm_fence_missing_start: 0,
        kms_flip_start_insert_failed: 0,
        drm_fence_insert_failed: 0,
        process_lifecycle_insert_failed: 0,
        drm_fence_ambiguous_waiter: 0,
        consumer_lost_intervals: 0,
        consumer_lost_frames: 0,
    };
    let records = vec![record(1_000, 7, 10, TaskClass::Game)];
    let status = state.observe_interval(
        1_000_000_000,
        1_000,
        &records,
        &drop_counters,
        identity(&records),
    );

    match status {
        BaselineWindowStatus::Collecting {
            elapsed_ms,
            scored_intervals,
            scored_samples,
            scored_task_count,
            drop_counter_total,
            reasons,
        } => {
            assert_eq!(elapsed_ms, 0);
            assert_eq!(scored_intervals, 1);
            assert_eq!(scored_samples, 10);
            assert_eq!(scored_task_count, 1);
            assert_eq!(drop_counter_total, 2);
            assert!(
                reasons
                    .iter()
                    .any(|reason| reason.contains("baseline window not complete"))
            );
        }
        other => panic!("expected collecting baseline status, got {other:?}"),
    }

    let mut accumulator = BaselineWindowAccumulator::default();
    accumulator.push_interval_records(&[
        record(3_000, 3, 1, TaskClass::Game),
        record(1_000, 1, 1, TaskClass::Game),
        record(2_000, 2, 1, TaskClass::Game),
    ]);
    let ordered_elapsed = accumulator
        .ordered_records()
        .into_iter()
        .map(|record| record.elapsed_ms)
        .collect::<Vec<_>>();
    assert_eq!(ordered_elapsed, vec![1_000, 2_000, 3_000]);

    state.reset();
    assert_eq!(state.config(), &config());
    assert!(!state.status(2_000_000_000).is_ready());
}
