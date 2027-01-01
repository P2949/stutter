use serde_json::json;

use super::{
    super::super::{
        AttemptSlot, ProtonSource,
        long_receipt::{LongSessionRecord, SessionProcess},
    },
    *,
};

fn record(index: u32, completed: bool) -> AttemptRecord {
    AttemptRecord {
        slot: AttemptSlot {
            study_sha256: "a".repeat(64),
            context_sha256: "b".repeat(64),
            index,
            arm: ProtonSource::Ge,
            attempt: 0,
        },
        outcome: if completed {
            AttemptOutcome::Completed {
                evidence_sha256: "c".repeat(64),
            }
        } else {
            AttemptOutcome::Failed {
                code: "ExitedWithoutNativeResult".into(),
            }
        },
    }
}

fn long_like(index: u32) -> AttemptEvidenceV1 {
    AttemptEvidenceV1 {
        schema_version: 1,
        slot_index: index,
        average_fps: 1.0,
        native_completion: None,
        long_session: Some(Box::new(LongSessionRecord {
            unit_id: "unit".into(),
            definition_sha256: "d".repeat(64),
            started_unix: 1,
            ended_unix: 2,
            measurement_started_ms: 0,
            measurement_ended_ms: 1,
            settlement_started_ms: Some(1),
            settled_at_ms: Some(1),
            process: SessionProcess {
                pid: stutter_core::ids::Pid::new(7),
                start_ticks: 70,
                uid: 1000,
            },
            phases: Vec::new(),
            max_poll_gap_seconds: None,
            input: None,
            settled: true,
            display_sha256: Some("9".repeat(64)),
            runtime: None,
            scene: None,
        })),
        thermal: None,
        identity: None,
    }
}

/// A window of the game process `start_ticks` of slot 0 with every guard flag raised or none.
fn window(start_ticks: u64, p99: f64, limited: bool) -> Value {
    json!({ "attempt": 0, "pid": 7, "start_ticks": start_ticks, "guards": { "frame_p99_ms": p99,
            "frame_samples": 100, "thermal_degraded": limited, "cpu_power_limited": limited,
            "gpu_power_limited": limited } })
}

/// Failures are counted per build, guard flags only where a window was observed, and a placeholder FPS is never a mean.
#[test]
fn figures_come_from_their_own_population_or_are_absent() {
    let records = [record(0, true), record(1, false)];
    let evidence = BTreeMap::from([(0, long_like(0))]);
    let none = summarize(&records, &evidence, &BTreeMap::new()).unwrap();
    assert_eq!(none["ge"]["attempts_sealed"], 2);
    assert_eq!(none["ge"]["attempts_failed"], 1);
    assert_eq!(none["ge"]["mean_fps"], Value::Null);
    assert_eq!(none["ge"]["thermal_degraded_windows"], Value::Null);
    let window = json!({ "attempt": 0, "pid": 7, "start_ticks": 70, "guards": { "frame_p99_ms": 12.5,
                         "frame_samples": 100, "thermal_degraded": true, "cpu_power_limited": false,
                         "gpu_power_limited": false } });
    let seen = summarize(&records, &evidence, &tallied(&[window])).unwrap();
    assert_eq!(seen["ge"]["stutter_p99_frame_ms"]["mean"], 12.5);
    // The redacted export accepts what this produces, means and all, and nothing of another shape.
    assert!(is_typed(&seen), "{seen}");
    assert!(is_typed(&none), "{none}");
    let mut bare = seen.clone();
    bare["ge"]["stutter_p99_frame_ms"] = json!(12.5);
    assert!(!is_typed(&bare));
    let mut extra = seen.clone();
    extra["ge"]["stutter_p99_frame_ms"]["path"] = json!("/home/someone");
    assert!(!is_typed(&extra));
    assert_eq!(seen["ge"]["thermal_degraded_windows"], 1);
    assert_eq!(seen["ge"]["cpu_power_limited_windows"], 0);
    assert_eq!(summarize(&[], &evidence, &BTreeMap::new()), None);
}

/// An interrupted try and the retry that completed the slot are two game processes under one slot index; only the
/// sealed one is summarized.
#[test]
fn an_interrupted_try_of_a_slot_adds_nothing_to_its_sealed_figures() {
    let mut retried = record(0, true);
    retried.slot.attempt = 1;
    let evidence = BTreeMap::from([(0, long_like(0))]);
    let windows = tallied(&[window(60, 90.0, true), window(70, 10.0, false)]);

    let out = summarize(&[retried], &evidence, &windows).unwrap();

    assert_eq!(out["ge"]["observed_windows"], 1);
    assert_eq!(out["ge"]["stutter_p99_frame_ms"]["mean"], 10.0);
    assert_eq!(out["ge"]["thermal_degraded_windows"], 0);
}

/// The interrupted try's thermal flags do not cost its build a place on the front of the final report.
#[test]
fn an_interrupted_try_does_not_move_the_build_ranking() {
    let mut control = record(0, true);
    control.slot.arm = ProtonSource::ValveStable;
    let mut retried = record(1, true);
    retried.slot.attempt = 1;
    let evidence = BTreeMap::from([(0, long_like(0)), (1, long_like(1))]);
    let mut interrupted = window(60, 90.0, true);
    interrupted["attempt"] = json!(1);
    let mut sealed = window(70, 8.0, false);
    sealed["attempt"] = json!(1);
    let windows = tallied(&[window(70, 12.0, false), interrupted, sealed]);

    let out = summarize(&[control, retried], &evidence, &windows).unwrap();

    let (best, _) = crate::autotune::research::final_bundle::ranking_front(&out).unwrap();
    assert_eq!(best, ["ge", "valve_stable"], "the two sealed runs tie");
}

fn tallied(windows: &[Value]) -> BTreeMap<Incarnation, Tally> {
    let mut tallies = BTreeMap::new();
    for window in windows {
        add_window(&mut tallies, window);
    }
    tallies
}
