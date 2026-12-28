//! Evidence written while its study still runs.

use super::*;

/// A chunk already on disk that is not this window's (one a crashed daemon left) keeps the window in memory.
#[test]
fn a_chunk_left_by_another_window_is_never_read_back_as_this_one() {
    use crate::autotune::research::resident_observer::{SharedResident, WINDOWS_FILE, archive};
    let Rig {
        root,
        attempts,
        study,
        ..
    } = rig();
    let resident: SharedResident = Default::default();
    let mut attempts = attempts.with_resident(resident.clone());
    attempts.parent.max_evidence_bytes = 1024 * 1024;
    let dir = root.path().join("studies").join(&study.study_sha256[..16]);
    for private in [root.path().join("studies"), dir.clone()] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let handle = std::fs::File::open(&dir).unwrap();
    let left = (archive::chunk_name(WINDOWS_FILE, 0), b"{}".to_vec());
    archive::write(&handle, attempts.parent.uid, &[left]).unwrap();
    resident.lock().unwrap().arm(target(), Some(0), 1_000);
    resident.lock().unwrap().end_attempt(1_100);
    attempts.stream_resident(&study);
    assert_eq!(resident.lock().unwrap().released(), 0);
    assert!(attempts.record_resident(&study).is_err());
}

/// An ended attempt's window is on disk while the study still runs, without a manifest a reader would accept; the
/// study's own archive then writes the same bytes.
#[test]
fn a_twenty_minute_admitted_rate_window_streams_seals_and_replays_without_loss() {
    use super::super::super::stream::live_name;
    use crate::autotune::research::resident_observer::{
        SharedResident, WINDOWS_FILE, archive, release::LIVE_BATCH,
    };
    let Rig {
        root,
        attempts,
        study,
        ..
    } = rig();
    let resident: SharedResident = Default::default();
    let mut attempts = attempts.with_resident(resident.clone());
    attempts.parent.max_evidence_bytes = 64 * 1024 * 1024;
    let dir = root.path().join("studies").join(&study.study_sha256[..16]);
    for private in [root.path().join("studies"), dir.clone()] {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&private).unwrap();
        std::fs::set_permissions(&private, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let first = dir.join(archive::chunk_name(WINDOWS_FILE, 0));
    let uid = crate::syscall::geteuid();
    let pid = std::process::id();
    let start_ticks =
        crate::process_tree::process_starttime_at(std::path::Path::new("/proc"), pid).unwrap();
    let target = ChildTarget {
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks,
        uid,
    };
    resident.lock().unwrap().arm(target, Some(0), 1_000);
    attempts.stream_resident(&study);
    assert!(!first.exists(), "a running attempt is not written");

    let mut histogram = LatencyHistogram::new();
    histogram.record(2_000_000);
    let mut interval = IntervalRecord {
        process_pid: Some(pid),
        process_start_ticks: Some(start_ticks),
        class: TaskClass::Game,
        samples: 1,
        max_ns: 2_000_000,
        histogram: histogram.snapshot(),
        psi_read: true,
        ..Default::default()
    };
    let (seconds, fps) = (1_200u64, 120u64);
    for second in 0..seconds {
        let at = 1_000 + second;
        let mut observer = resident.lock().unwrap();
        if second + 1 == seconds {
            // The test process does not own a DRM fd; bind the renderer fixture for the final recorded host look.
            observer.set_render_nodes_for_test(&["renderD128"]);
        }
        interval.elapsed_ms = (second + 1) * 1_000;
        observer.observe_intervals_at(std::slice::from_ref(&interval), 0, at);
        observer.observe_gpu_at(
            &crate::recorder::GpuSample {
                elapsed_ms: interval.elapsed_ms,
                render_node: Some("renderD128".into()),
                ..Default::default()
            },
            at,
            Some(
                crate::autotune::research::resident_observer::guard_events::origin::fixture_origin(
                ),
            ),
        );
        observer.observe_cpu_freq_at(
            &crate::recorder::CpuFreqRecord {
                elapsed_ms: interval.elapsed_ms,
                freq_khz: 3_800_000,
                timestamp_ns: 1_000_000_000 + interval.elapsed_ms * 1_000_000,
                ..Default::default()
            },
            at,
        );
        for frame in 0..fps {
            observer.observe_frame_at(
                &crate::recorder::FrameEvent {
                    elapsed_ms: second * 1_000 + frame * 1_000 / fps,
                    frametime_ms: 1_000.0 / fps as f64,
                },
                at,
                Some(crate::autotune::research::resident_observer::guard_events::origin::fixture_origin()),
            );
        }
        drop(observer);
        if second % 10 == 0 {
            attempts.stream_resident(&study);
        }
    }
    let live = dir.join(live_name(0, 0));
    let batch: serde_json::Value = serde_json::from_slice(&std::fs::read(&live).unwrap()).unwrap();
    assert_eq!(batch["from"], 0);
    assert_eq!(batch["events"].as_array().map(Vec::len), Some(LIVE_BATCH));
    let ended = 1_000 + seconds;
    resident.lock().unwrap().end_attempt(ended);
    {
        let observer = resident.lock().unwrap();
        let window = &observer.finished()[0];
        assert!(!window.guard_events_truncated && !window.epochs_truncated);
        assert_eq!(window.lost_events, 0);
        use crate::autotune::research::resident_observer::guard_events::GuardEvent;
        let event_heap = window.guard_events.capacity() * std::mem::size_of::<GuardEvent>()
            + window
                .guard_events
                .iter()
                .map(|event| match event {
                    GuardEvent::Gpu { sample, .. } => {
                        sample.render_node.as_ref().map_or(0, String::capacity)
                    }
                    _ => 0,
                })
                .sum::<usize>();
        let epoch_heap = window.epochs.capacity() * std::mem::size_of_val(&window.epochs[0])
            + window
                .epochs
                .iter()
                .map(|epoch| epoch.counts.capacity() * std::mem::size_of::<u64>())
                .sum::<usize>();
        assert!(event_heap + epoch_heap < 64 * 1024 * 1024);
    }
    attempts.stream_resident(&study);
    assert!(!live.exists(), "superseded by the attempt's chunk");
    assert!(
        resident.lock().unwrap().finished()[0]
            .guard_events
            .is_empty(),
        "written events are released from memory"
    );
    assert_eq!(resident.lock().unwrap().released(), 1);
    assert!(resident.lock().unwrap().finished()[0].epochs.is_empty());
    let early = std::fs::read(&first).expect("written as soon as it ended");
    assert!(!dir.join(WINDOWS_FILE).exists(), "no manifest yet");
    let windows = attempts.record_resident(&study).unwrap();
    // A seal that fails after this is retried with the same windows.
    assert_eq!(
        attempts.record_resident(&study).unwrap().len(),
        windows.len()
    );
    assert!(!windows.is_empty());
    attempts.release_resident(windows.len()).unwrap();
    assert!(resident.lock().unwrap().finished().is_empty());
    // Sealing does not read the released windows back into memory; a consumer loads the one it needs from its chunk.
    assert!(windows[0].epochs.is_empty() && windows[0].guard_events.is_empty());
    let handle = std::fs::File::open(&dir).unwrap();
    let (events, epochs) =
        crate::autotune::research::driver_attempts::stream::load_window(&handle, uid, 0)
            .expect("read back from its chunks");
    assert_eq!(epochs.len() as u64, seconds);
    assert_eq!(
        epochs.iter().map(|epoch| epoch.events).sum::<u64>(),
        seconds
    );
    assert_eq!(events.len() as u64, seconds * (fps + 3));
    assert!(
        crate::autotune::research::driver_attempts::stream::load_window(&handle, uid, 1).is_none(),
        "no chunk, no window"
    );
    assert_eq!(std::fs::read(&first).unwrap(), early);
    let events = archive::rows_for_test(
        &dir,
        crate::autotune::research::resident_observer::guard_events::FILE,
    );
    assert_eq!(events[0]["events"][1]["kind"], "gpu");
    assert_eq!(archive::rows_for_test(&dir, WINDOWS_FILE).len(), 1);
    let bytes: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().metadata().unwrap().len())
        .sum();
    let studies = std::fs::File::open(root.path().join("studies")).unwrap();
    let spend = crate::autotune::research::campaign_budget::spent(&studies, uid, 0).unwrap();
    assert_eq!(spend.evidence_bytes, bytes);
    assert!(bytes < attempts.parent.max_evidence_bytes);

    // Send the full admitted-rate window through the same resident verifier the child verifier uses.
    let process = crate::autotune::research::child_verify::AttemptProcess {
        slot: 0,
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks,
        uid,
        started_unix: 1_000,
        completed_unix: ended,
    };
    let window = windows[0].clone();
    assert!(!window.guard_events_truncated && !window.epochs_truncated);
    let observation = crate::autotune::research::resident_observer::resident_entry(
        &window,
        &process,
        &window.cgroup,
        true,
        true,
        false,
    );
    let observation_path = dir.join(crate::autotune::research::resident_observation::FILE);
    crate::autotune::research::report_store::write_new(
        &std::fs::File::open(&dir).unwrap(),
        crate::autotune::research::resident_observation::FILE,
        &serde_json::to_vec(&serde_json::json!({"schema": 2, "attempts": [observation]})).unwrap(),
    )
    .unwrap();
    assert!(observation_path.is_file());
    let updated_spend =
        crate::autotune::research::campaign_budget::spent(&studies, uid, 0).unwrap();
    assert_eq!(
        updated_spend.evidence_bytes,
        bytes + std::fs::metadata(&observation_path).unwrap().len(),
        "the child verification receipt is charged with the streamed archive"
    );
    assert!(updated_spend.evidence_bytes < attempts.parent.max_evidence_bytes);
    crate::autotune::research::child_verify_rules::resident_status(
        &studies,
        &study.study_sha256[..16],
        uid,
        &[process],
    )
    .expect("the actual child-verification rule accepts the complete archived window");
}
