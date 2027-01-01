//! What each attempt's signal rows say, from the shapes the study's own producers write.

use super::*;
use crate::{
    autotune::research::{
        resident_observer::{ResidentObserver, window_record},
        telemetry_observer::AttemptTelemetry,
    },
    metrics::{IntervalRecord, LatencyHistogram},
    process_tree::TaskClass,
};

fn evidence() -> AttemptEvidenceV1 {
    serde_json::from_value(json!({ "schema_version": 1, "slot_index": 3, "average_fps": 90.0 }))
        .unwrap()
}

fn row<'a>(rows: &'a [Value], signal: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["signal"] == signal)
        .expect(signal)
}

fn process() -> AttemptProcess {
    AttemptProcess {
        slot: 3,
        pid: 10.into(),
        start_ticks: 1,
        uid: 1000,
        started_unix: 100,
        completed_unix: 200,
    }
}

/// A receipt as the observer writes it, with `inside` frames in the process's window and `outside` before it.
fn receipt(inside: u32, outside: u32, verdict: &'static str) -> Value {
    serde_json::to_value(AttemptTelemetry {
        attempt: Some(3),
        pid: 10.into(),
        start_ticks: 1,
        uid: 1000,
        frames: u64::from(inside) + u64::from(outside),
        delivered_frames: u64::from(inside) + u64::from(outside),
        old_epoch_frames: 0,
        unplaced_rows: 0,
        replayed_rows: 0,
        source_bound_to_game: true,
        dropped_frames: 2,
        unexplained_gaps: 1,
        source_healthy: true,
        snapshots: 1,
        source_epochs: 1,
        source_generation: Some(7),
        frame_seconds: [(50, outside), (150, inside)].into_iter().collect(),
        frame_seconds_truncated: false,
        competing_targets: 0,
        clock_alignment_ns: Some(10),
        frame_verdict: verdict,
    })
    .unwrap()
}

fn frame_row(receipts: &[Value], process: Option<&AttemptProcess>) -> Value {
    let rows = rows(3, &evidence(), receipts, process, None);
    assert!(is_typed(&rows.clone().into()));
    row(&rows, "frames").clone()
}

#[test]
fn an_absent_signal_is_unavailable_and_present_timing_is_never_requested() {
    let rows = rows(3, &evidence(), &[], None, None);
    assert_eq!(rows.len(), SIGNALS.len());
    for signal in SIGNALS
        .iter()
        .filter(|signal| **signal != "native_benchmark")
    {
        assert_eq!(row(&rows, signal)["quality"], "Unavailable", "{signal}");
        assert!(row(&rows, signal)["population"].is_null(), "{signal}");
        assert!(row(&rows, signal)["dropped"].is_null(), "{signal}");
    }
    assert_eq!(row(&rows, "native_benchmark")["quality"], "Unattested");
    let present = row(&rows, "driver_present_timing");
    assert_eq!(present["reason"], "NotRequested");
    assert!(present["unit"].is_null());
    assert!(is_typed(&rows.into()));
}

#[test]
fn the_frame_row_counts_the_window_and_reads_eligible_only_where_the_verifier_would() {
    let process = process();
    let good = receipt(5_000, 100, "Eligible");
    let frames = frame_row(std::slice::from_ref(&good), Some(&process));
    assert_eq!(
        [
            &frames["population"],
            &frames["floor"],
            &frames["dropped"],
            &frames["source_epoch"],
            &frames["quality"],
            &frames["clock"]
        ],
        [
            &json!(5_000),
            &json!(2_400),
            &json!(3),
            &json!(7),
            &json!("Eligible"),
            &json!("monotonic_aligned")
        ]
    );
    // Enough frames in total, too few inside the window.
    let short = frame_row(&[receipt(100, 5_000, "Eligible")], Some(&process));
    assert_eq!(
        [&short["population"], &short["quality"]],
        [&json!(100), &json!("BelowFloor")]
    );
    // A retried slot, a receipt about another process and an attempt that named none.
    let twice = frame_row(&[good.clone(), good.clone()], Some(&process));
    assert_eq!(twice["quality"], "Unattested");
    let mut other = good.clone();
    other["start_ticks"] = json!(2);
    assert_eq!(frame_row(&[other], Some(&process))["quality"], "Unattested");
    let unnamed = frame_row(std::slice::from_ref(&good), None);
    assert!(unnamed["population"].is_null());
    assert_eq!(unnamed["quality"], "Unattested");
    assert_eq!(
        frame_row(&[receipt(5_000, 0, "Lossy")], Some(&process))["quality"],
        "Lossy"
    );
    let mut unseen = good;
    unseen["snapshots"] = json!(0);
    let unseen = frame_row(&[unseen], Some(&process));
    assert!(unseen["population"].is_null() && unseen["dropped"].is_null());
    assert_eq!(unseen["quality"], "Unavailable");
}

#[test]
fn the_resident_rows_come_from_the_raw_window_with_its_floors_and_losses() {
    let target = crate::autotune::research::action_child::ChildTarget {
        pid: 10.into(),
        start_ticks: 1,
        uid: 1000,
    };
    let mut observer = ResidentObserver::default();
    observer.arm(target, Some(3), 110);
    let mut histogram = LatencyHistogram::new();
    histogram.record(500_000);
    observer.observe_intervals(
        &[IntervalRecord {
            process_pid: Some(10),
            process_start_ticks: Some(1),
            class: TaskClass::Game,
            samples: 1,
            max_ns: 500_000,
            histogram: histogram.snapshot(),
            ..Default::default()
        }],
        0,
    );
    for _ in 0..12 {
        observer.observe_gpu(&crate::recorder::GpuSample {
            render_node: Some("renderD128".into()),
            ..Default::default()
        });
    }
    let finished = observer.freeze(190).remove(0);
    let (slot, mut window) = Window::of(&window_record(&finished)).unwrap();
    assert_eq!(slot, 3);
    let read = rows(3, &evidence(), &[], None, Some(&window));
    let figures = |signal| {
        let row = row(&read, signal);
        (row["population"].clone(), row["quality"].clone())
    };
    assert_eq!(figures("gpu_activity"), (json!(12), json!("Recorded")));
    assert_eq!(figures("pressure_stall"), (json!(0), json!("BelowFloor")));
    assert_eq!(figures("runnable_latency"), (json!(1), json!("BelowFloor")));
    assert!(is_typed(&read.clone().into()));
    let other = Window {
        start_ticks: 2,
        ..window
    };
    let process = process();
    assert!(window_of(&[other, window], Some(&process)).is_some_and(|one| one.start_ticks == 1));
    assert!(window_of(&[window, window], Some(&process)).is_none());
    assert!(window_of(&[other], Some(&process)).is_none());
    window.lost = 4;
    let lossy = rows(3, &evidence(), &[], None, Some(&window));
    assert_eq!(row(&lossy, "runnable_latency")["quality"], "Lossy");
    assert_eq!(row(&lossy, "runnable_latency")["dropped"], 4);
    let mut invented = lossy;
    invented[0]["provider"] = "somewhere".into();
    assert!(!is_typed(&invented.into()));
}
