//! What each attempt's signal rows say, from the shapes the study's own producers write.

use super::*;
use crate::autotune::research::telemetry_observer::AttemptTelemetry;

fn evidence() -> AttemptEvidenceV1 {
    serde_json::from_value(json!({ "schema_version": 1, "slot_index": 3, "average_fps": 90.0 }))
        .unwrap()
}

fn row<'a>(rows: &'a [Value], signal: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["signal"] == signal)
        .expect(signal)
}

#[test]
fn an_absent_signal_is_unavailable_and_present_timing_is_never_requested() {
    let rows = rows(3, &evidence(), None, None);
    assert_eq!(rows.len(), 8);
    for signal in ["frames", "runnable_latency", "gpu_busy", "cpu_temperature"] {
        assert_eq!(row(&rows, signal)["quality"], "Unavailable", "{signal}");
        assert!(row(&rows, signal)["population"].is_null(), "{signal}");
    }
    assert_eq!(row(&rows, "native_benchmark")["quality"], "Unattested");
    let present = row(&rows, "driver_present_timing");
    assert_eq!(present["quality"], "NotRequested");
    assert!(present["unit"].is_null() && present["population"].is_null());
    assert!(is_typed(&rows.into()));
}

#[test]
fn the_frame_row_carries_the_receipt_s_own_figures_and_the_scheduler_row_its_floor() {
    let receipt = serde_json::to_value(AttemptTelemetry {
        attempt: Some(3),
        pid: 10.into(),
        start_ticks: 1,
        uid: 1000,
        frames: 5_000,
        delivered_frames: 5_000,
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
        frame_seconds: Vec::new(),
        frame_seconds_truncated: false,
        competing_targets: 0,
        clock_alignment_ns: Some(10),
        frame_verdict: "Lossy",
    })
    .unwrap();
    let observation = json!({ "slot": 3, "runnable_events": 10, "runnable_lost": 0 });
    let rows = rows(3, &evidence(), Some(&receipt), Some(&observation));
    let frames = row(&rows, "frames");
    assert_eq!(
        [
            &frames["population"],
            &frames["floor"],
            &frames["dropped"],
            &frames["source_epoch"]
        ],
        [&json!(5_000), &json!(2_400), &json!(3), &json!(7)]
    );
    assert_eq!(frames["quality"], "Lossy");
    assert_eq!(frames["clock"], "monotonic_aligned");
    let runnable = row(&rows, "runnable_latency");
    assert_eq!(runnable["quality"], "BelowFloor");
    assert_eq!(runnable["population"], 10);
    assert!(is_typed(&rows.clone().into()));
    let mut invented = rows;
    invented[0]["provider"] = "somewhere".into();
    assert!(!is_typed(&invented.into()));
}
