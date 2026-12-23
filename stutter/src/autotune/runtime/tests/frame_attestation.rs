//! A frame source belongs to the target it was launched with, and to no other. These tests drive
//! the real reconcile path with a source attached to this test process as "game A".
use std::path::Path;

use super::*;
use crate::{
    autotune::observation::WorkloadIdentity,
    game_run::LaunchRecord,
    recorder::FrameEvent,
    telemetry::{
        frame_source::{Attribution, MeasurementStage},
        launch_discovery::DiscoveredLaunch,
        managed_source::ManagedFrameSource,
        proc_view::live_process,
        quality::StreamQuality,
    },
};

fn identity(pid: u32, ticks: Option<u64>) -> WorkloadIdentity {
    WorkloadIdentity {
        root_pid: pid,
        process_starttime_ticks: ticks,
        exe_dev: None,
        exe_ino: None,
        cgroup_path: None,
        focus_kind: None,
        class_distribution: Default::default(),
        stable_hash: "h".into(),
    }
}

/// A runtime with a managed source bound to this process, some frames and an attestation.
fn runtime_with_source() -> (AutotuneRuntime, u32, u64) {
    let pid = std::process::id();
    let live = live_process(Path::new("/proc"), pid).unwrap();
    let launch = DiscoveredLaunch {
        dir: std::env::temp_dir(),
        record: LaunchRecord {
            launch_id: "g".into(),
            boot_id: "b".into(),
            uid: crate::syscall::geteuid(),
            pid,
            start_ticks: live.start_ticks,
            argv: vec!["game".into()],
            mangohud_requested: true,
        },
        live: live.clone(),
    };
    let mut runtime = runtime();
    let source = ManagedFrameSource::new(launch, crate::syscall::geteuid());
    runtime.frame_source = Some(source.shared_status());
    runtime.managed_source = Some(source);
    runtime.controller.window.push_frame(FrameEvent {
        elapsed_ms: 1_000,
        frametime_ms: 16.0,
    });
    runtime
        .controller
        .window
        .attest_frame_stream(StreamQuality {
            attribution: Attribution::ValidatedDirect,
            stage: MeasurementStage::ApplicationFrame,
            unexplained_sequence_gaps: 0,
            dropped_frames: 0,
            alignment_uncertainty_ms: 0.5,
            source_healthy: true,
        });
    (runtime, pid, live.start_ticks)
}

#[test]
fn the_source_of_game_a_is_retired_the_moment_the_target_is_game_b() {
    let (mut runtime, pid, ticks) = runtime_with_source();
    // Same target: the source stays.
    runtime.reconcile_frame_source(Some(&identity(pid, Some(ticks))));
    assert!(runtime.managed_source.is_some());
    assert_eq!(runtime.controller.window.frame_count(), 1);

    // Game B (a different pid) is now the target: A's source, frames and attestation are gone
    // before anything can be polled or attested for B.
    runtime.reconcile_frame_source(Some(&identity(pid.wrapping_add(7), Some(ticks))));
    assert!(runtime.managed_source.is_none());
    assert!(runtime.frame_source.is_none());
    assert_eq!(runtime.controller.window.frame_count(), 0);
    assert!(runtime.controller.window.frame_stream().is_none());
}

#[test]
fn a_replaced_process_or_a_lost_identity_also_retires_the_source() {
    // Same pid, different start time: the pid was reused by another process.
    let (mut reused, pid, ticks) = runtime_with_source();
    reused.reconcile_frame_source(Some(&identity(pid, Some(ticks + 1))));
    assert!(reused.managed_source.is_none());

    // No resolved identity at all: no target, so no source.
    let (mut lost, _, _) = runtime_with_source();
    lost.reconcile_frame_source(None);
    assert!(lost.managed_source.is_none());
    assert_eq!(lost.controller.window.frame_count(), 0);

    // A target without a verified start time cannot be matched to a launch.
    let (mut unverified, pid, _) = runtime_with_source();
    unverified.reconcile_frame_source(Some(&identity(pid, None)));
    assert!(unverified.managed_source.is_none());
}

/// A managed source's frames carry a measured origin into the research record only while the monitor states its clock and the
/// alignment is bounded (Audit 32 section 5); the bound includes both clocks' millisecond quantization.
#[test]
fn a_managed_frame_states_its_origin_only_from_a_stated_monitor_clock_and_a_bounded_alignment() {
    use crate::{
        autotune::research::resident_observer::guard_events::origin::MAX_UNCERTAINTY_NS,
        metrics::source_clock::{ClockBracket, MonitorClockAnchor},
    };
    let anchor = MonitorClockAnchor {
        boot_id: stutter_core::boot::current_boot_id().unwrap(),
        origin: ClockBracket {
            monotonic_before_ns: 10,
            boottime_ns: 15,
            realtime_ns: 20,
            monotonic_after_ns: 12,
        },
    };
    let origin =
        |anchor, uncertainty| super::super::frame_source::frame_origin(anchor, uncertainty, 7, 2);
    assert!(origin(None, 0.5).is_none(), "no monitor clock stated");
    assert!(
        origin(Some(&anchor), f64::NAN).is_none(),
        "an alignment not yet bounded"
    );
    let tight = origin(Some(&anchor), 0.4).unwrap();
    assert_eq!(
        tight.uncertainty_ns, 1_500_000,
        "1.4 ms measured, stated by its 0.25 ms class"
    );
    assert!(tight.uncertainty_ns <= MAX_UNCERTAINTY_NS && tight.acquired);
    assert_eq!((tight.generation, tight.lost_before), (7, 2));
    assert_eq!(tight.boot_id, anchor.boot_id);
    // A bound past the direct-frame rule is stated as it is; the guards, not the producer, refuse to place it.
    assert!(origin(Some(&anchor), 1.5).unwrap().uncertainty_ns > MAX_UNCERTAINTY_NS);
}

/// While a managed source supplies frames with their origin, the monitor's origin-less frames do not reach the research
/// observer: one attempt never mixes the two.
#[test]
fn monitor_frames_without_an_origin_stay_out_of_the_research_record_while_a_managed_source_runs() {
    use crate::{
        autotune::research::{
            action_child::ChildTarget,
            resident_observer::{ResidentObserver, SharedResident},
        },
        session_events::MonitorEvent,
    };
    let (mut runtime, pid, ticks) = runtime_with_source();
    let resident: SharedResident =
        std::sync::Arc::new(std::sync::Mutex::new(ResidentObserver::default()));
    runtime.set_research_resident(Some(resident.clone()));
    let target = ChildTarget {
        pid: pid.into(),
        start_ticks: ticks,
        uid: crate::syscall::geteuid(),
    };
    resident.lock().unwrap().arm(target, Some(0), 100);
    let frame = || MonitorEvent::Frame {
        event: Box::new(FrameEvent {
            elapsed_ms: 2_000,
            frametime_ms: 8.0,
        }),
    };
    runtime.on_event(frame()).unwrap();
    let windows = resident.lock().unwrap().freeze(200);
    assert!(
        windows[0].guard_events.is_empty(),
        "no origin-less frame was kept"
    );
    // Without a managed source the monitor's frames are the record, as before.
    runtime.managed_source = None;
    resident.lock().unwrap().arm(target, Some(1), 300);
    runtime.on_event(frame()).unwrap();
    let windows = resident.lock().unwrap().freeze(400);
    assert_eq!(windows.last().unwrap().guard_events.len(), 1);
}

/// The monitor's interval records state the clock their times are on; the runtime takes it from them, and a changed clock (or a
/// monitor restart) starts a new frame generation so frames placed against the old one are never read as the same source.
#[test]
fn the_monitor_clock_comes_from_its_interval_records_and_a_new_one_is_a_new_generation() {
    use crate::{
        autotune::research::action_epochs::{fixture_timing, fixture_timing_at},
        ebpf_loader::DropCountersSnapshot,
        recorder::IntervalRecord,
        session_events::MonitorEvent,
    };
    let (mut runtime, _, _) = runtime_with_source();
    let interval = |timing| MonitorEvent::Interval {
        elapsed_ms: 1_000,
        records: vec![IntervalRecord {
            elapsed_ms: 1_000,
            samples: 1,
            scheduler_timing: timing,
            ..Default::default()
        }],
        drop_counters: DropCountersSnapshot::default(),
    };
    let start = runtime.frame_generation;
    runtime.on_event(interval(None)).unwrap();
    assert!(
        runtime.monitor_anchor.is_none(),
        "no clock stated, none assumed"
    );
    let timing = fixture_timing(1_000);
    runtime.on_event(interval(Some(timing.clone()))).unwrap();
    assert_eq!(runtime.monitor_anchor.as_ref(), Some(&timing.anchor));
    let first = runtime.frame_generation;
    assert_ne!(first, start);
    runtime
        .on_event(interval(Some(fixture_timing(1_000))))
        .unwrap();
    assert_eq!(
        runtime.frame_generation, first,
        "the same clock is the same generation"
    );
    let other = fixture_timing_at(1_000, 7);
    assert_ne!(other.anchor, timing.anchor);
    runtime.on_event(interval(Some(other))).unwrap();
    assert_ne!(runtime.frame_generation, first);
}

/// A GPU sample whose read the sampler bracketed reaches the research record with its origin on the stated monitor clock, in the
/// monitor clock's own generation (a new frame source does not unsettle it); one read off that clock, or not bracketed, carries
/// none.
#[test]
fn a_bracketed_gpu_read_carries_its_origin_on_the_monitor_clock_and_an_unbracketed_one_none() {
    use crate::{
        autotune::research::{
            action_child::ChildTarget,
            action_epochs::fixture_timing,
            resident_observer::{ResidentObserver, SharedResident, guard_events::GuardEvent},
        },
        ebpf_loader::DropCountersSnapshot,
        metrics::source_clock::{AcquisitionRange, ClockBracket},
        recorder::{GpuSample, IntervalRecord},
        session_events::MonitorEvent,
    };
    let (mut runtime, pid, ticks) = runtime_with_source();
    let resident: SharedResident =
        std::sync::Arc::new(std::sync::Mutex::new(ResidentObserver::default()));
    runtime.set_research_resident(Some(resident.clone()));
    let timing = fixture_timing(5_000);
    runtime
        .on_event(MonitorEvent::Interval {
            elapsed_ms: 5_000,
            records: vec![IntervalRecord {
                elapsed_ms: 5_000,
                samples: 1,
                scheduler_timing: Some(timing.clone()),
                ..Default::default()
            }],
            drop_counters: DropCountersSnapshot::default(),
        })
        .unwrap();
    let clock_generation = runtime.clock_generation;
    // A new frame source starts a new frame generation, never a new clock generation.
    runtime.frame_generation = runtime.frame_generation.wrapping_add(5);
    let target = ChildTarget {
        pid: pid.into(),
        start_ticks: ticks,
        uid: crate::syscall::geteuid(),
    };
    resident.lock().unwrap().arm(target, Some(0), 100);
    let origin_ns = timing.anchor.origin.monotonic_before_ns;
    let at = |offset_ns: u64, suspended: u64| ClockBracket {
        monotonic_before_ns: origin_ns + offset_ns,
        boottime_ns: origin_ns + offset_ns + 22 + suspended,
        realtime_ns: 0,
        monotonic_after_ns: origin_ns + offset_ns,
    };
    let gpu = |acquisition| MonitorEvent::GpuSample {
        sample: Box::new(GpuSample {
            elapsed_ms: 6_000,
            render_node: Some("renderD128".into()),
            ..Default::default()
        }),
        acquisition,
    };
    let read = AcquisitionRange {
        start: at(6_000_200_000, 0),
        end: at(6_003_000_000, 0),
    };
    runtime.on_event(gpu(Some(read))).unwrap();
    runtime.on_event(gpu(None)).unwrap();
    let across_suspend = AcquisitionRange {
        start: at(6_000_200_000, 0),
        end: at(6_003_000_000, 2_000_000_000),
    };
    runtime.on_event(gpu(Some(across_suspend))).unwrap();
    let windows = resident.lock().unwrap().freeze(200);
    let origins: Vec<_> = windows[0]
        .guard_events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Gpu { origin, .. } => Some(origin.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(origins.len(), 3);
    let stated = origins[0]
        .as_ref()
        .expect("a bracketed read on the monitor clock");
    assert_eq!(stated.generation, clock_generation);
    assert_eq!(stated.boot_id, timing.anchor.boot_id);
    // The read ended 3 ms after its stamp: the whole read is covered, stated by its power-of-two class.
    assert!(stated.uncertainty_ns >= 3_000_000 && stated.uncertainty_ns <= 4_194_304);
    assert!(origins[1].is_none() && origins[2].is_none());
}

/// A campaign whose frozen intent declares managed capture shares its study-owned capture root with the runtime; the bound game's
/// frames are discovered there through the ordinary frame source, with no configured root (Audit 37 section 3). Removing the root
/// retires the source at once.
#[test]
fn a_declared_study_capture_root_is_where_the_bound_game_is_discovered() {
    use std::os::unix::fs::PermissionsExt;

    use crate::autotune::research::managed_capture::{
        CaptureProducer, InstrumentationContractV1, bind_process, prepare, study_capture_root,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let compat = dir.path().join("study/compatdata");
    std::fs::create_dir_all(&compat).unwrap();
    let contract = InstrumentationContractV1 {
        version: 1,
        producer: CaptureProducer::MangoHudFrameLog,
    };
    let uid = crate::syscall::geteuid();
    let (capture, _) = prepare(&contract, &compat, uid).unwrap();
    let pid = std::process::id();
    let ticks = live_process(Path::new("/proc"), pid).unwrap().start_ticks;
    let boot_id = crate::telemetry::identity::read_boot_id().unwrap();
    bind_process(&capture, uid, &boot_id, pid, ticks).unwrap();

    let mut runtime = runtime();
    assert!(!runtime.frame_capture_enabled());
    runtime.set_research_capture_root(Some(study_capture_root(&compat).unwrap()));
    assert!(runtime.frame_capture_enabled());
    runtime.poll_frame_source(Some(&identity(pid, Some(ticks))));
    let source = runtime
        .managed_source
        .as_ref()
        .expect("the bound capture is discovered");
    assert_eq!(source.launch().dir, capture.dir);
    assert_eq!(source.launch().record.start_ticks, ticks);
    assert!(runtime.frame_source.is_some());

    runtime.set_research_capture_root(None);
    assert!(runtime.managed_source.is_none());
    assert!(runtime.frame_source.is_none());
    assert!(!runtime.frame_capture_enabled());
}

/// A managed source's frames are counted once, for the attempt's own process; frames read before their placement was
/// bounded are reported lost before the first placed one, and a bus frame never joins them.
/// A loaded host can leave every poll without a bounded placement, so no frame is placed; that is the correct fail-closed
/// outcome, not the one under test. A round that placed nothing is retried with a fresh runtime, as the composed studies do.
#[test]
fn managed_frames_reach_the_receipt_once_and_withheld_ones_are_reported_lost() {
    assert!(
        (0..20).any(|_| managed_frames_round()),
        "no round placed a frame"
    );
}

fn managed_frames_round() -> bool {
    use std::{io::Write as _, os::unix::fs::PermissionsExt};

    use crate::{
        autotune::research::{
            action_child::ChildTarget,
            resident_observer::{ResidentObserver, SharedResident, guard_events::GuardEvent},
            telemetry_observer::{SharedTelemetry, TelemetryObserver},
        },
        metrics::source_clock::{ClockBracket, MonitorClockAnchor},
        session_events::MonitorEvent,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let log = dir.path().join("game_2026.csv");
    std::fs::write(&log, "fps,frametime,elapsed\n").unwrap();
    let (mut runtime, pid, ticks) = runtime_with_source();
    let mut launch = runtime.managed_source.as_ref().unwrap().launch().clone();
    launch.dir = dir.path().to_path_buf();
    runtime.set_research_capture_root(Some(dir.path().to_path_buf()));
    let source = ManagedFrameSource::new(launch, crate::syscall::geteuid());
    runtime.frame_source = Some(source.shared_status());
    runtime.managed_source = Some(source);
    runtime.monitor_anchor = Some(MonitorClockAnchor {
        boot_id: stutter_core::boot::current_boot_id().unwrap(),
        origin: ClockBracket {
            monotonic_before_ns: 10,
            boottime_ns: 15,
            realtime_ns: 20,
            monotonic_after_ns: 12,
        },
    });
    let target = ChildTarget {
        pid: pid.into(),
        start_ticks: ticks,
        uid: crate::syscall::geteuid(),
    };
    let resident: SharedResident =
        std::sync::Arc::new(std::sync::Mutex::new(ResidentObserver::default()));
    runtime.set_research_resident(Some(resident.clone()));
    resident.lock().unwrap().arm(target, Some(0), 100);
    let telemetry: SharedTelemetry =
        std::sync::Arc::new(std::sync::Mutex::new(TelemetryObserver::default()));
    runtime.research_telemetry = Some(telemetry.clone());
    telemetry.lock().unwrap().arm(target, Some(0));

    let mut file = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    let mut source_ms = 1_000_u64;
    let mut written = 0_u64;
    for _ in 0..6 {
        for _ in 0..3 {
            source_ms += 16;
            writeln!(file, "60,16.6,{}", source_ms * 1_000_000).unwrap();
            written += 1;
        }
        runtime.poll_frame_source(Some(&identity(pid, Some(ticks))));
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    runtime
        .on_event(MonitorEvent::Frame {
            event: Box::new(FrameEvent {
                elapsed_ms: 2_000,
                frametime_ms: 8.0,
            }),
        })
        .unwrap();

    let windows = resident.lock().unwrap().freeze(200);
    let lost: Vec<u64> = windows[0]
        .guard_events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Frame { origin, .. } => Some(origin.as_ref().unwrap().lost_before),
            _ => None,
        })
        .collect();
    let placed = lost.len() as u64;
    if placed == 0 {
        return false;
    }
    assert!(placed < written, "{placed} of {written}");
    // Every row is in the record, named as lost in front of it, or still waiting to be named by the next placed frame (a poll
    // whose placement is not bounded).
    // A loaded host can leave a later poll unbounded too, so its rows are named in front of a later frame.
    assert_eq!(
        placed + lost.iter().sum::<u64>() + runtime.frame_withheld,
        written,
        "{lost:?}"
    );
    assert!(
        lost[0] >= 3,
        "the first, unbounded poll is reported lost: {lost:?}"
    );
    let mut telemetry = telemetry.lock().unwrap();
    telemetry.end_attempt();
    assert_eq!(telemetry.take_receipts()[0].frames, placed);
    true
}

/// Frame rows withheld before a source is retired (a focus change before its next poll) are sealed into the attempt's record
/// as a loss, not dropped with the counter.
#[test]
fn retiring_a_source_seals_the_rows_it_withheld_into_the_attempt_record() {
    use crate::autotune::research::{
        action_child::ChildTarget,
        resident_observer::{ResidentObserver, SharedResident, guard_events::GuardEvent},
    };
    let (mut runtime, pid, ticks) = runtime_with_source();
    let resident: SharedResident =
        std::sync::Arc::new(std::sync::Mutex::new(ResidentObserver::default()));
    runtime.set_research_resident(Some(resident.clone()));
    let target = ChildTarget {
        pid: pid.into(),
        start_ticks: ticks,
        uid: crate::syscall::geteuid(),
    };
    resident.lock().unwrap().arm(target, Some(0), 100);
    runtime.frame_withheld = 3;
    runtime.retire_frame_source();
    assert_eq!(runtime.frame_withheld, 0);
    let windows = resident.lock().unwrap().freeze(200);
    assert!(
        windows[0]
            .guard_events
            .iter()
            .any(|event| matches!(event, GuardEvent::FrameLoss { lost: 3, .. })),
        "{:?}",
        windows[0].guard_events
    );
}

/// The same owed loss at a phase boundary: `clear_measurement_window` seals it into the attempt that incurred it before
/// the window resets, so it neither vanishes nor lands in the next attempt.
#[test]
fn a_phase_boundary_seals_the_rows_the_ending_phase_owes_into_its_own_attempt() {
    use crate::autotune::research::{
        action_child::ChildTarget,
        resident_observer::{ResidentObserver, SharedResident, guard_events::GuardEvent},
    };
    let (mut runtime, pid, ticks) = runtime_with_source();
    let resident: SharedResident =
        std::sync::Arc::new(std::sync::Mutex::new(ResidentObserver::default()));
    runtime.set_research_resident(Some(resident.clone()));
    let target = ChildTarget {
        pid: pid.into(),
        start_ticks: ticks,
        uid: crate::syscall::geteuid(),
    };
    resident.lock().unwrap().arm(target, Some(0), 100);
    runtime.frame_withheld = 4;
    runtime.clear_measurement_window();
    assert_eq!(runtime.frame_withheld, 0);
    // A second boundary owes nothing more: no double count.
    runtime.clear_measurement_window();
    let windows = resident.lock().unwrap().freeze(200);
    let sealed: u64 = windows[0]
        .guard_events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::FrameLoss { lost, .. } => Some(*lost),
            _ => None,
        })
        .sum();
    assert_eq!(sealed, 4, "{:?}", windows[0].guard_events);
}
