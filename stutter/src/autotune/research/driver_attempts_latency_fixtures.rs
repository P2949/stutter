//! Windows for the action-latency fixtures, counted through the real resident observer, so the sealed record a test
//! needs is built by the same collectors and the same cut as production: the attempt's own epochs, over the stretch the
//! receipt says the action was held.

use crate::{
    autotune::research::{
        action_child::ChildTarget,
        resident_observer::{AttemptResident, ResidentObserver},
    },
    metrics::{IntervalRecord, LatencyHistogram},
    process_tree::TaskClass,
    recorder::{CpuFreqRecord, FrameEvent, GpuSample},
};

/// Deterministic apply and settlement brackets that share the fixture epoch source clock.
pub(super) fn gate_clocks(
    applied_source_ms: u64,
    settled_source_ms: u64,
    unix_origin: u64,
) -> [crate::metrics::source_clock::ClockBracket; 2] {
    [applied_source_ms, settled_source_ms].map(|source_ms| {
        let mut bracket =
            crate::autotune::research::action_epochs::fixture_timing_at(source_ms, unix_origin)
                .capture;
        // Match the fixture monitor anchor's measured +22 ns boottime offset.
        bracket.boottime_ns = bracket.monotonic_before_ns + 22;
        bracket
    })
}

/// Deterministic samples immediately before and after a whole-second controller exposure boundary.
pub(super) fn gate_boundary_clocks(
    boundary_unix: u64,
    unix_origin: u64,
) -> [crate::metrics::source_clock::ClockBracket; 2] {
    let delta_ms = boundary_unix
        .saturating_sub(unix_origin)
        .saturating_mul(1_000);
    [delta_ms.saturating_sub(100), delta_ms.saturating_add(100)].map(|source_ms| {
        let mut bracket =
            crate::autotune::research::action_epochs::fixture_timing_at(source_ms, unix_origin)
                .capture;
        bracket.boottime_ns = bracket.monotonic_before_ns + 22;
        bracket
    })
}

thread_local! {
    static TICKS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// A clock for observers fed by a test loop that has no times of its own. Each attempt starts its own session at unix
/// 5000 and walks it in 20-second steps (to 6190, the end of the synthetic session), so the epochs of every attempt fall
/// across any treated interval a fixture's receipts name.
pub(super) fn clock() -> crate::autotune::research::resident_observer::TestClock {
    crate::autotune::research::resident_observer::TestClock {
        now: || {
            5_000
                + TICKS.with(|ticks| {
                    let next = ticks.get() + 1;
                    ticks.set(next);
                    (next * 20).min(1_190)
                })
        },
        arm: || TICKS.with(|ticks| ticks.set(0)),
    }
}

/// One attempt's finished window as the collectors would count it: an interval event every 20 s of the session, each of
/// 500 runnable events (450 at 0.5 ms and 50 at `tail_ns`), with the frame, GPU and CPU frequency events the guards need.
pub(super) fn fixture_window(
    target: ChildTarget,
    attempt: u32,
    started: u64,
    ended: u64,
    tail_ns: u64,
) -> AttemptResident {
    let mut observer = ResidentObserver::default();
    observer.arm(target, Some(attempt), started + 10);
    let mut histogram = LatencyHistogram::new();
    for _ in 0..450 {
        histogram.record(500_000);
    }
    for _ in 0..50 {
        histogram.record(tail_ns);
    }
    let (mut elapsed, mut at) = (0, started + 20);
    while at < ended {
        elapsed += 20_000;
        let timing = crate::autotune::research::action_epochs::fixture_timing_at(
            elapsed,
            at.saturating_sub(elapsed / 1_000),
        );
        let origin =
            crate::autotune::research::resident_observer::guard_events::origin::fixture_origin_on(
                &timing.anchor,
            );
        observer.observe_intervals_at(
            &[IntervalRecord {
                psi_read: true,
                elapsed_ms: elapsed,
                scheduler_timing: Some(timing),
                process_pid: Some(target.pid.as_u32()),
                process_start_ticks: Some(target.start_ticks),
                class: TaskClass::Game,
                samples: 500,
                max_ns: tail_ns,
                histogram: histogram.snapshot(),
                ..Default::default()
            }],
            0,
            at,
        );
        for frame in 0..100 {
            observer.observe_frame_at(
                &FrameEvent {
                    elapsed_ms: elapsed,
                    frametime_ms: 12.0 + f64::from(frame % 3),
                },
                at,
                Some(origin.clone()),
            );
        }
        observer.observe_gpu_at(
            &GpuSample {
                render_node: Some("renderD128".into()),
                elapsed_ms: elapsed,
                gpu_busy_percent: Some(60),
                gpu_clock_mhz: Some(2_000),
                temp_millidegrees: Some(60_000),
                ..Default::default()
            },
            at,
            Some(origin.clone()),
        );
        observer.observe_cpu_freq_at(
            &CpuFreqRecord {
                elapsed_ms: elapsed,
                cpu: 0,
                freq_khz: 4_000_000,
                timestamp_ns: 1_000_000_000 + elapsed * 1_000_000,
            },
            at,
        );
        observer.observe_cpu_throttle(
            elapsed,
            crate::autotune::cpu_throttle::CpuCounters::steady(),
            true,
        );
        at += 20;
    }
    observer.end_attempt(ended - 10);
    observer.freeze(ended - 10).remove(0)
}

/// One attempt's raw window as the resident runtime keeps it, for a study in which the planner evaluated the game 600 times
/// and never offered the action: the counters the sealed planner observation is checked against.
pub(super) fn raw_planner_window(
    process: (stutter_core::ids::Pid, u64, u32),
    attempt: u32,
    started: u64,
    ended: u64,
) -> serde_json::Value {
    serde_json::json!({
        "attempt": attempt, "cgroup": "", "pid": process.0, "start_ticks": process.1, "uid": process.2,
        "started_unix": started, "ended_unix": ended, "histogram": [], "max_ns": 0,
        "lost_events": 0, "invalid_intervals": 0, "target_changed": false, "epochs": [],
        "epochs_truncated": false, "cpu_samples": 600, "gpu_samples": 600, "cpu_freq_samples": 600,
        "psi_samples": 600, "gpu_devices": ["renderD128"], "gpu_unidentified": 0, "renderer_nodes": ["renderD128"], "gpu_hardware:renderD128=0000:00:00.0 fixture": 600, "unattributed_intervals": 0, "evaluations": 600, "denied_evaluations": 0,
        "affinity_candidates": 0, "cgroup_candidates": 0,
        "membership": { "members": [] },
    })
}

/// The raw guard events of `windows`, beside a study, as the resident runtime keeps them.
pub(super) fn write_guard_events(dir: &std::path::Path, windows: &[AttemptResident]) {
    use crate::autotune::research::resident_observer::{archive, guard_events};
    let events = guard_events::record(windows);
    archive::rewrite_for_test(
        dir,
        guard_events::FILE,
        events.as_array().map_or(&[][..], Vec::as_slice),
    );
}

/// Above the kernel's highest possible PID, so no process of the machine running the tests can share a fixture game's
/// number and be read as a changed target.
pub(super) const FIXTURE_PID_BASE: u32 = 5_000_000;
