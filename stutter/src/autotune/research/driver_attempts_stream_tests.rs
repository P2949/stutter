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
fn an_ended_attempts_window_is_written_before_the_study_is_sealed() {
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
    resident.lock().unwrap().arm(target(), Some(0), 1_000);
    attempts.stream_resident(&study);
    assert!(!first.exists(), "a running attempt is not written");
    let interval = IntervalRecord {
        process_pid: Some(PID),
        class: TaskClass::Game,
        samples: 1,
        max_ns: 2_000_000,
        histogram: {
            let mut histogram = LatencyHistogram::new();
            histogram.record(2_000_000);
            histogram.snapshot()
        },
        ..Default::default()
    };
    resident
        .lock()
        .unwrap()
        .observe_intervals_at(&[interval], 0, 1_040);
    resident.lock().unwrap().observe_gpu_at(
        &crate::recorder::GpuSample {
            render_node: Some("renderD128".into()),
            ..Default::default()
        },
        1_050,
    );
    // A running attempt's events are written in batches as they accumulate, and stay in memory.
    let sample = crate::recorder::GpuSample {
        render_node: Some("renderD128".into()),
        ..Default::default()
    };
    for at in 0..LIVE_BATCH as u64 {
        resident
            .lock()
            .unwrap()
            .observe_gpu_at(&sample, 1_051 + at / 1_000);
    }
    let live = dir.join(live_name(0, 0));
    attempts.stream_resident(&study);
    let batch: serde_json::Value = serde_json::from_slice(&std::fs::read(&live).unwrap()).unwrap();
    assert_eq!(batch["from"], 0);
    assert_eq!(batch["events"].as_array().map(Vec::len), Some(LIVE_BATCH));
    attempts.stream_resident(&study);
    assert!(
        !dir.join(live_name(0, 1)).exists(),
        "one event is not a batch"
    );
    resident.lock().unwrap().end_attempt(1_100);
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
    // Sealing does not read the released windows back into memory; a consumer loads the one it needs from its chunk.
    assert!(windows[0].epochs.is_empty() && windows[0].guard_events.is_empty());
    let uid = crate::syscall::geteuid();
    let handle = std::fs::File::open(&dir).unwrap();
    let (events, epochs) =
        crate::autotune::research::driver_attempts::stream::load_window(&handle, uid, 0)
            .expect("read back from its chunks");
    assert_eq!(epochs.len(), 1, "and the epochs too");
    assert_eq!(events.len(), LIVE_BATCH + 2);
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
}
