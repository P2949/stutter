use serde_json::json;

use super::*;

fn processes() -> Vec<AttemptProcess> {
    (0..2)
        .map(|slot| AttemptProcess {
            slot,
            pid: stutter_core::ids::Pid::new(100 + slot),
            start_ticks: 50 + u64::from(slot),
            uid: 1000,
            started_unix: 1_000,
            completed_unix: 1_100,
        })
        .collect()
}

fn entry(slot: u32) -> serde_json::Value {
    json!({
        "slot": slot, "pid": 100 + slot, "start_ticks": 50 + slot, "uid": 1000,
        "window_start_unix": 1_005, "window_end_unix": 1_095,
        "renderer_bound": true, "cgroup": "0::/app.slice/game", "cpu_samples": 60,
        "gpu_samples": 60, "psi_samples": 60, "lost_samples": 0, "owners_identified": true,
        "runnable_events": 5000, "runnable_lost": 0, "runnable_claim": false,
    })
}

fn record(edit: impl FnOnce(&mut serde_json::Value)) -> Vec<u8> {
    let mut value = json!({ "schema": 2, "attempts": [entry(0), entry(1)] });
    edit(&mut value);
    serde_json::to_vec(&value).unwrap()
}

#[test]
fn an_observation_of_every_completed_attempts_own_process_passes_and_each_gap_is_named() {
    assert_eq!(verify(&record(|_| {}), &processes()), Ok(()));
    let refused = |edit: &dyn Fn(&mut serde_json::Value), why: &'static str| {
        assert_eq!(verify(&record(edit), &processes()), Err(why));
    };
    refused(
        &|v| {
            v["attempts"].as_array_mut().unwrap().pop();
        },
        "ResidentObservationMissingForAnAttempt",
    );
    refused(
        &|v| v["attempts"][1] = v["attempts"][0].clone(),
        "ResidentObservationMissingForAnAttempt",
    );
    refused(
        &|v| v["attempts"][0]["pid"] = 999.into(),
        "ResidentObservationForAnotherProcess",
    );
    refused(
        &|v| v["attempts"][0]["window_start_unix"] = 900.into(),
        "ResidentObservationOutsideTheAttempt",
    );
    refused(
        &|v| v["attempts"][1]["window_end_unix"] = 2_000.into(),
        "ResidentObservationOutsideTheAttempt",
    );
    refused(
        &|v| v["attempts"][0]["renderer_bound"] = false.into(),
        "ResidentObservationIncomplete",
    );
    refused(
        &|v| v["attempts"][1]["owners_identified"] = false.into(),
        "ResidentObservationIncomplete",
    );
    refused(
        &|v| v["attempts"][0]["lost_samples"] = 1.into(),
        "ResidentObservationSourceLossy",
    );
    refused(
        &|v| v["attempts"][0]["psi_samples"] = 3.into(),
        "ResidentObservationTooSparse",
    );
    refused(
        &|v| v["attempts"].as_array_mut().unwrap().push(entry(5)),
        "ResidentObservationForNoCompletedAttempt",
    );
    refused(&|v| v["schema"] = 1.into(), "ResidentObservationInvalid");
    assert_eq!(
        verify(b"nope", &processes()),
        Err("ResidentObservationInvalid")
    );
}

#[test]
fn the_runnable_event_floor_binds_only_an_attempt_that_claims_a_runnable_measurement() {
    // A quiet, valid benchmark with few runnable events is fully observed and passes.
    let quiet = record(|v| {
        for slot in 0..2 {
            v["attempts"][slot]["runnable_events"] = 12.into();
        }
    });
    assert_eq!(verify(&quiet, &processes()), Ok(()));
    // The same attempt used for a runnable-latency claim must meet the floor and be lossless.
    let claimed = |events: u64, lost: u64| {
        record(|v| {
            v["attempts"][0]["runnable_claim"] = true.into();
            v["attempts"][0]["runnable_events"] = events.into();
            v["attempts"][0]["runnable_lost"] = lost.into();
        })
    };
    assert_eq!(
        verify(&claimed(999, 0), &processes()),
        Err("ResidentObservationRunnableFloor")
    );
    assert_eq!(
        verify(&claimed(5000, 2), &processes()),
        Err("ResidentObservationRunnableFloor")
    );
    assert_eq!(verify(&claimed(1000, 0), &processes()), Ok(()));
}

fn raw_window(slot: u32, members: serde_json::Value) -> serde_json::Value {
    let node = "renderD128";
    let mut window = json!({
        "attempt": slot, "pid": 100 + slot, "start_ticks": 50 + slot,
        "lost_events": 0, "invalid_intervals": 0, "target_changed": false,
        "histogram": [{"count": 3000}, {"count": 2000}],
        "membership": {"members": members},
        "cpu_samples": 60, "gpu_samples": 60, "psi_samples": 60,
        "gpu_unidentified": 0, "gpu_devices": [node], "renderer_nodes": [node],
        "unattributed_intervals": 0, "cgroup": "0::/app.slice/game",
        "started_unix": 1_005, "ended_unix": 1_095,
    });
    window[format!(
        "{}{node}=",
        crate::autotune::research::resident_observer::host_probe::HARDWARE
    )] = 1.into();
    window
}

fn honest_members(slot: u32) -> serde_json::Value {
    json!([
        {"pid": 100 + slot, "start_ticks": 50 + slot, "samples": 4000},
        {"pid": 300 + slot, "start_ticks": 70, "samples": 1000},
    ])
}

/// What a member sum alone cannot see: duplicate entries that split one process's count, and members that are not in
/// one sorted, unique order, still sum to the histogram (A48-06).
#[test]
fn member_attribution_must_be_unique_and_ordered() {
    let windows = |edit: &dyn Fn(&mut Vec<serde_json::Value>)| {
        let mut all = vec![
            raw_window(0, honest_members(0)),
            raw_window(1, honest_members(1)),
        ];
        edit(&mut all);
        serde_json::Value::Array(all)
    };
    let bytes = record(|_| {});
    let check = |all: &serde_json::Value| matches_windows(&bytes, all, &processes());
    assert_eq!(check(&windows(&|_| {})), Ok(()));
    // The same process listed twice with its count split: the total is unchanged.
    assert!(
        check(&windows(&|all| {
            all[0]["membership"]["members"] = json!([
                {"pid": 100, "start_ticks": 50, "samples": 2000},
                {"pid": 100, "start_ticks": 50, "samples": 2000},
                {"pid": 300, "start_ticks": 70, "samples": 1000},
            ]);
        }))
        .is_err()
    );
    // The same members out of order.
    assert!(
        check(&windows(&|all| {
            all[0]["membership"]["members"] = json!([
                {"pid": 300, "start_ticks": 70, "samples": 1000},
                {"pid": 100, "start_ticks": 50, "samples": 4000},
            ]);
        }))
        .is_err()
    );
}
