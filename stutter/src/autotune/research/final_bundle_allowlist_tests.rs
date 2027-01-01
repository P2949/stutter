use super::*;

#[test]
fn child_receipt_slots_must_join_unique_completed_attempts() {
    let mut child = serde_json::json!({
        "completed_attempts": [0, 1],
        "completed_processes": [{ "slot": 1 }],
        "telemetry_receipts": [{ "attempt": 0 }]
    });
    assert!(projection::child_receipt_attempts_match(&child));
    child["completed_processes"][0]["slot"] = 2.into();
    assert!(!projection::child_receipt_attempts_match(&child));
    child["completed_processes"][0]["slot"] = 1.into();
    child["completed_attempts"] = serde_json::json!([0, 0]);
    assert!(!projection::child_receipt_attempts_match(&child));
    child["completed_attempts"] = Value::Null;
    assert!(!projection::child_receipt_attempts_match(&child));
    // A try that never completed still left its telemetry.
    child["completed_attempts"] = serde_json::json!([1]);
    child["completed_processes"] = serde_json::json!([{ "slot": 1 }]);
    assert!(projection::child_receipt_attempts_match(&child));
    child["completed_attempts"] = Value::Null;
    child["completed_processes"] = Value::Null;
    child["telemetry_receipts"] = Value::Null;
    assert!(projection::child_receipt_attempts_match(&child));
}

#[test]
fn action_latency_projection_closes_nested_tails_and_reconciles_its_verdict() {
    let tail = serde_json::json!({
        "events": 1200,
        "p95_ns": 1_000_000,
        "p99_ns": null,
        "max_ns": 3_000_000
    });
    let mut result = serde_json::json!({
        "objective": "game_runnable_latency",
        "pairs": 3,
        "improved": 2,
        "regressed": 0,
        "no_effect": 0,
        "unresolved": 0,
        "inconclusive": 1,
        "invalid": 0,
        "percentile_resolution": "histogram_bucket",
        "p99_change_percent": null,
        "measured": [
            { "off_slot": 0, "on_slot": 1, "outcome": "improved", "off": tail, "on": tail },
            { "off_slot": 2, "on_slot": 3, "outcome": "improved", "off": tail, "on": tail },
            { "off_slot": 4, "on_slot": 5, "outcome": "inconclusive", "off": tail, "on": tail }
        ],
        "decision": "inconclusive"
    });
    assert!(projection::action_latency(&result));

    for pair in result["measured"].as_array_mut().unwrap() {
        pair["off"]["p99_ns"] = 2_000_000.into();
        pair["on"]["p99_ns"] = 1_000_000.into();
    }
    result["p99_change_percent"] = serde_json::json!({
        "mean": 50.0,
        "ci95_low": 50.0,
        "ci95_high": 50.0
    });
    assert!(projection::action_latency(&result));
    result["p99_change_percent"]["ci95_high"] = 51.0.into();
    assert!(
        !projection::action_latency(&result),
        "the interval is reconstructed"
    );
    result["p99_change_percent"] = Value::Null;
    for pair in result["measured"].as_array_mut().unwrap() {
        pair["off"]["p99_ns"] = Value::Null;
        pair["on"]["p99_ns"] = Value::Null;
    }

    result["measured"][0]["off"] = serde_json::json!({ "secret": "/home/private" });
    assert!(!projection::action_latency(&result));

    result["measured"][0]["off"] = tail;
    result["inconclusive"] = 0.into();
    result["decision"] = "keep".into();
    assert!(
        !projection::action_latency(&result),
        "outcome counts must reconcile"
    );

    result["inconclusive"] = 1.into();
    result["decision"] = "keep".into();
    assert!(
        !projection::action_latency(&result),
        "keep requires every pair decided"
    );

    result["decision"] = "inconclusive".into();
    result["measured"][2]["off_slot"] = 0.into();
    assert!(
        !projection::action_latency(&result),
        "attempt slots cannot be reused"
    );
}

#[test]
fn feature_effect_projection_uses_closed_verdict_codes() {
    let effect = serde_json::json!({
        "status": "native_context_consistent_unqualified",
        "pairs": 4,
        "numeric_verdict": "improved",
        "mean_effect_percent": 2.5,
        "ci_low_percent": 1.0,
        "ci_high_percent": 4.0
    });
    assert!(projection::feature_effect(&effect));
    let mut altered = effect;
    altered["numeric_verdict"] = "arbitrary text".into();
    assert!(!projection::feature_effect(&altered));
}

#[test]
fn process_and_telemetry_projections_reject_duplicate_slots_and_invalid_time_order() {
    let processes = serde_json::json!([
        { "slot": 0, "pid": "<ID>", "start_ticks": "<ID>", "uid": "<ID>",
          "started_unix": 10, "completed_unix": 20 }
    ]);
    assert!(projection::completed_processes(&processes));
    let mut reversed = processes.clone();
    reversed[0]["completed_unix"] = 9.into();
    assert!(!projection::completed_processes(&reversed));
    let mut duplicate = processes.clone();
    let process = duplicate[0].clone();
    duplicate.as_array_mut().unwrap().push(process);
    assert!(!projection::completed_processes(&duplicate));

    let telemetry = serde_json::json!([
        { "attempt": 0, "pid": "<ID>", "start_ticks": "<ID>", "uid": "<ID>",
          "frames": 10, "source_bound_to_game": true, "dropped_frames": 0,
          "unexplained_gaps": 0, "source_healthy": true, "snapshots": 1,
          "source_epochs": 1, "frame_seconds": [[100, 800], [101, 800]],
          "frame_seconds_truncated": false, "competing_targets": 0,
          "clock_alignment_ns": 1, "frame_verdict": "Eligible" }
    ]);
    assert!(projection::telemetry_receipts(&telemetry));
    let mut unordered = telemetry.clone();
    unordered[0]["frame_seconds"] = serde_json::json!([[101, 800], [100, 800]]);
    assert!(!projection::telemetry_receipts(&unordered));
    let mut repeated_attempt = telemetry.clone();
    let receipt = repeated_attempt[0].clone();
    repeated_attempt.as_array_mut().unwrap().push(receipt);
    // A retried slot has one receipt per try; an unmeasured source has no alignment.
    assert!(projection::telemetry_receipts(&repeated_attempt));
    let mut produced = telemetry.clone();
    produced[0]["clock_alignment_ns"] = Value::Null;
    produced[0]["source_generation"] = 3.into();
    for verdict in ["ClockUncertain", "TooFewFrames", "Stale", "Lossy"] {
        produced[0]["frame_verdict"] = verdict.into();
        assert!(projection::telemetry_receipts(&produced), "{verdict}");
    }
    produced[0]["frame_verdict"] = "/home/someone".into();
    assert!(!projection::telemetry_receipts(&produced));

    // And the observer's own record, unmeasured clock and all.
    let receipt = crate::autotune::research::telemetry_observer::AttemptTelemetry {
        attempt: Some(0),
        pid: stutter_core::ids::Pid::new(7),
        start_ticks: 9,
        uid: 1000,
        frames: 2,
        delivered_frames: 2,
        old_epoch_frames: 0,
        unplaced_rows: 0,
        replayed_rows: 0,
        source_bound_to_game: false,
        dropped_frames: 0,
        unexplained_gaps: 0,
        source_healthy: false,
        snapshots: 1,
        source_epochs: 1,
        source_generation: Some(4),
        frame_seconds: vec![(100, 2)],
        frame_seconds_truncated: false,
        competing_targets: 0,
        clock_alignment_ns: None,
        frame_verdict: "ClockUncertain",
    };
    assert!(projection::telemetry_receipts(&serde_json::json!([
        receipt
    ])));
}

#[test]
fn only_system_roots_may_remain_as_absolute_paths() {
    for kept in [
        "ran /nix/store/abc-proton/files ok",
        "\"/proc/self/stat\"",
        "https://example.org/a/b and/or 3/4 N/A",
        "<HOME>/summary.json /<HOME>",
    ] {
        assert!(!unlisted_path(kept), "{kept}");
    }
    for refused in [
        "\"/mnt/games/steam/steamapps\"",
        "path=/srv/data/x",
        "(/opt/private/tool)",
        "/data",
        "failed:/mnt/games/x",
        "a,/srv/x",
        "{/srv/x}",
        "file:///mnt/games/x",
    ] {
        assert!(unlisted_path(refused), "{refused}");
    }
}

#[test]
fn only_the_files_the_bundle_defines_are_copied_and_no_path_climbs() {
    assert!(listed_file("report.json") && !listed_file("notes.json"));
    for climbing in ["see ../secret", "<HOME>/a/../b", "\"../x\"", "a/.."] {
        assert!(parent_component(climbing), "{climbing}");
    }
    for fine in ["wait... what", "a..b", "1..10 frames", "https://x.org/a/b"] {
        assert!(!parent_component(fine), "{fine}");
    }
}

#[test]
fn the_verify_result_schema_is_exactly_the_verdicts_own_fields() {
    let verdict = crate::autotune::research::verdict::Verdict {
        reconstruction_passed: true,
        raw_files_verified: true,
        loaded_runtime_qualified: true,
        child_studies_qualified: true,
        child_reports_verified: true,
        restoration_verified: true,
        final_gate_qualified: true,
        historical_evidence_qualified: true,
        qualification_scope: "QualifiedEndToEnd",
        historical_notes: Vec::new(),
        disposition: "Qualified",
        gates: Vec::new(),
    };
    let value = serde_json::to_value(&verdict).unwrap();
    let mut written: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    written.sort_unstable();
    let mut listed = schema_keys("verify-result.json").unwrap().to_vec();
    listed.sort_unstable();
    assert_eq!(written, listed);
}

#[test]
fn the_report_schema_is_the_report_structs_own_keys() {
    let report = crate::autotune::research::report::ResearchReportV1 {
        schema_version: 1,
        intent_sha256: String::new(),
        attempts_scheduled: 0,
        attempts_sealed: 0,
        attempts_completed: 0,
        unqualified_evidence: Vec::new(),
        failures: Vec::new(),
        control: crate::autotune::research::ProtonSource::ValveStable,
        arms: Vec::new(),
        treatment: None,
        primary_metric: None,
        gpu_load: None,
    };
    let value = serde_json::to_value(&report).unwrap();
    let listed = schema_keys("report.json").unwrap();
    let written: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    // Every key written is listed, and the only listed keys not written are optional report fields.
    assert!(written.iter().all(|key| listed.contains(key)));
    let mut absent: Vec<&&str> = listed.iter().filter(|key| !written.contains(key)).collect();
    absent.sort_unstable();
    assert_eq!(
        absent,
        [
            &"failures",
            &"gpu_load",
            &"primary_metric",
            &"treatment",
            &"unqualified_evidence"
        ]
    );
}

#[test]
fn keys_are_schema_words_not_data() {
    assert!(keys_are_words(&serde_json::json!({"a_b": [{"c-d": 1}]})));
    assert!(!keys_are_words(&serde_json::json!({"x": {"/home/me": 1}})));
    assert!(!keys_are_words(
        &serde_json::json!({"76561198000000001 played": 1})
    ));
}

#[test]
fn capability_feature_projection_matches_the_typed_catalog() {
    let rows: Vec<_> = crate::autotune::research::features::feature_dispositions()
        .into_iter()
        .map(|(source, factor, disposition)| {
            serde_json::json!({
                "source": format!("{source:?}"),
                "factor": format!("{factor:?}"),
                "disposition": disposition
            })
        })
        .collect();
    let matrix = serde_json::json!({
        "advanced_cases_3_2": crate::autotune::research::crosswalk::advanced_cases::matrix(&[], &Value::Null),
        "cell_status": crate::autotune::research::crosswalk::cell_status::grid(&[], &serde_json::Value::Null),
        "child_studies": [],
        "effective_graphics": {
            "confirmed": 0, "contradicted": 0, "unproven": 0, "not_specified": 0,
            "all_resolutions_confirmed": false,
            "note": "unproven means the game's own result did not report the rendered resolution; it is never assumed to match"
        },
        "feature_dispositions": rows,
        "feature_controls": super::super::controls(),
        "native_setting_values": [],
        "integration_coverage": super::super::super::integration_matrix()
    });
    assert!(
        typed_projection_holds("capability-matrix.json", &matrix),
        "{matrix:#}"
    );
    let mut tampered = matrix.clone();
    tampered["integration_coverage"]["integrations"][0]["unexpected"] = true.into();
    assert!(!typed_projection_holds("capability-matrix.json", &tampered));

    let mut missing_cell = matrix.clone();
    missing_cell["feature_dispositions"]
        .as_array_mut()
        .unwrap()
        .pop();
    assert!(!typed_projection_holds(
        "capability-matrix.json",
        &missing_cell
    ));

    let mut duplicate_cell = matrix.clone();
    duplicate_cell["feature_dispositions"][0] = duplicate_cell["feature_dispositions"][1].clone();
    assert!(!typed_projection_holds(
        "capability-matrix.json",
        &duplicate_cell
    ));
}

fn latency_result(improved: u64, decision: &str, ci_low: f64) -> Value {
    let tail = |p99: u64| serde_json::json!({ "events": 1200, "p95_ns": 1_000_000, "p99_ns": p99, "max_ns": 3_000_000 });
    let pair = |slot: u64, outcome: &str| {
        serde_json::json!({ "off_slot": slot * 2, "on_slot": slot * 2 + 1, "outcome": outcome,
            "off": tail(2_000_000), "on": tail(1_000_000) })
    };
    let rows: Vec<Value> = (0..4)
        .map(|n| {
            pair(
                n,
                if n < improved {
                    "improved"
                } else {
                    "no_effect"
                },
            )
        })
        .collect();
    serde_json::json!({
        "objective": "game_runnable_latency", "pairs": 4, "improved": improved, "regressed": 0,
        "no_effect": 4 - improved, "unresolved": 0, "inconclusive": 0, "invalid": 0,
        "percentile_resolution": "histogram_bucket",
        "p99_change_percent": { "mean": 50.0, "ci95_low": ci_low, "ci95_high": 50.0 },
        "measured": rows, "decision": decision
    })
}

#[test]
fn a_latency_verdict_is_recomputed_from_the_pairs_not_taken_from_its_label() {
    let threshold = crate::autotune::objective::DEFAULT_MIN_IMPROVEMENT_PERCENT;
    // 3 improved + 1 without effect, interval clear of the threshold: keep is the verdict.
    // Interval pinned to the reconstructed 50% so only the verdict is varied.
    assert!(projection::action_latency(&latency_result(3, "keep", 50.0)));
    assert!(
        !projection::action_latency(&latency_result(3, "null", 50.0)),
        "a false null"
    );
    assert!(!projection::action_latency(&latency_result(
        3,
        "inconclusive",
        50.0
    )));
    // A majority that does not exist cannot be kept.
    assert!(!projection::action_latency(&latency_result(
        2, "keep", 50.0
    )));
    assert!(projection::action_latency(&latency_result(2, "null", 50.0)));
    assert!(threshold > 0.0);

    // A tail whose p95 exceeds its p99 is refused.
    let mut inverted = latency_result(3, "keep", 50.0);
    inverted["measured"][0]["off"]["p95_ns"] = 9_000_000.into();
    assert!(!projection::action_latency(&inverted));

    // So is one whose percentile exceeds its maximum.
    let mut beyond = latency_result(3, "keep", 50.0);
    beyond["measured"][0]["off"]["max_ns"] = 1_500_000.into();
    assert!(!projection::action_latency(&beyond));
}

#[test]
fn an_interval_whose_lower_bound_is_under_the_threshold_is_not_a_keep() {
    let tail = |p99: u64| serde_json::json!({ "events": 1200, "p95_ns": 500_000, "p99_ns": p99, "max_ns": 3_000_000 });
    // Pair p99 changes of 60, 2, 55 and 1 percent: a majority improved, yet the interval reaches below the threshold.
    let ons = [800_000_u64, 1_960_000, 900_000, 1_980_000];
    let changes: Vec<f64> = ons
        .iter()
        .map(|on| 100.0 * (2_000_000.0 - *on as f64) / 2_000_000.0)
        .collect();
    let interval = crate::autotune::statistics::paired_interval(&changes, 0.95).unwrap();
    assert!(interval.low < crate::autotune::objective::DEFAULT_MIN_IMPROVEMENT_PERCENT);
    let result = |decision: &str| {
        let rows: Vec<Value> = ons
            .iter()
            .enumerate()
            .map(|(n, on)| {
                serde_json::json!({ "off_slot": n * 2, "on_slot": n * 2 + 1, "outcome": "improved",
                    "off": tail(2_000_000), "on": tail(*on) })
            })
            .collect();
        serde_json::json!({
            "objective": "game_runnable_latency", "pairs": 4, "improved": 4, "regressed": 0,
            "no_effect": 0, "unresolved": 0, "inconclusive": 0, "invalid": 0,
            "percentile_resolution": "histogram_bucket",
            "p99_change_percent": { "mean": interval.mean, "ci95_low": interval.low, "ci95_high": interval.high },
            "measured": rows, "decision": decision
        })
    };
    assert!(
        !projection::action_latency(&result("keep")),
        "a keep below the threshold"
    );
    assert!(projection::action_latency(&result("inconclusive")));
}
