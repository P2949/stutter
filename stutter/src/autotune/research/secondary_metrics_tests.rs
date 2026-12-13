use serde_json::json;

use super::{
    super::super::{AttemptSlot, ProtonSource},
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
        long_session: None,
        thermal: None,
    }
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
    let window = json!({ "attempt": 0, "guards": { "frame_p99_ms": 12.5, "frame_samples": 100,
                         "thermal_degraded": true, "cpu_power_limited": false, "gpu_power_limited": false } });
    let seen = summarize(&records, &evidence, &tallied(&[window])).unwrap();
    assert_eq!(seen["ge"]["stutter_p99_frame_ms"]["mean"], 12.5);
    assert_eq!(seen["ge"]["thermal_degraded_windows"], 1);
    assert_eq!(seen["ge"]["cpu_power_limited_windows"], 0);
    assert_eq!(summarize(&[], &evidence, &BTreeMap::new()), None);
}

fn tallied(windows: &[Value]) -> BTreeMap<u32, Tally> {
    let mut tallies = BTreeMap::new();
    for window in windows {
        add_window(&mut tallies, window);
    }
    tallies
}
