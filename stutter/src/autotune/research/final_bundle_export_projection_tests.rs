use super::*;

#[test]
fn child_report_rows_are_a_closed_projection_with_typed_optional_sections() {
    let child = json!({
        "study": "ab12",
        "profile": null,
        "stage": null,
        "study_result": null,
        "reconstruction": null,
        "raw_files_verified": null,
        "problem": null,
        "action_receipts": null,
        "action_latency_result": null,
        "prefix_cohort": null,
        "replication": null,
        "telemetry_receipts": null,
        "completed_attempts": [],
        "completed_processes": [],
        "report": null,
        "feature_states": {
            "configured": false,
            "activated": null,
            "functional": "Unknown",
            "measured": false
        }
    });
    let comparison = |child| {
        json!({
            "note": "in funnel mode the comparison is in the verified child reports; the flat campaign report covers only the flat schedule",
            "flat_campaign_report": null,
            "child_reports": [child]
        })
    };
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&comparison(child.clone())).unwrap()
            )],
            &local()
        )
        .is_ok()
    );

    let mut unknown = child.clone();
    unknown["private_command"] = json!("safe-looking command");
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&comparison(unknown)).unwrap()
            )],
            &local()
        )
        .is_err()
    );

    let mut malformed = child;
    malformed["feature_states"] = json!("configured");
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&comparison(malformed)).unwrap()
            )],
            &local()
        )
        .is_err()
    );

    let mut nested_unknown = json!({
        "study": "ab12",
        "profile": null,
        "stage": null,
        "study_result": null,
        "reconstruction": null,
        "raw_files_verified": null,
        "problem": null,
        "action_receipts": null,
        "action_latency_result": null,
        "prefix_cohort": null,
        "replication": null,
        "telemetry_receipts": null,
        "completed_attempts": [],
        "completed_processes": [],
        "report": null,
        "feature_states": {
            "configured": true,
            "activated": true,
            "functional": "BackendWitnessedOnly",
            "measured": false,
            "private_path": "/home/private/save"
        }
    });
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&comparison(nested_unknown.clone())).unwrap()
            )],
            &local()
        )
        .is_err()
    );
    nested_unknown["feature_states"] = json!({
        "configured": true,
        "activated": true,
        "functional": "BackendWitnessedOnly",
        "measured": false
    });
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&comparison(nested_unknown)).unwrap()
            )],
            &local()
        )
        .is_ok()
    );
}

#[test]
fn child_process_and_telemetry_arrays_are_typed_and_identifiers_are_redacted() {
    let child = json!({
        "study": "ab12",
        "profile": null,
        "stage": null,
        "study_result": null,
        "reconstruction": null,
        "raw_files_verified": null,
        "problem": null,
        "action_receipts": null,
        "action_latency_result": null,
        "prefix_cohort": null,
        "replication": null,
        "telemetry_receipts": [{
            "attempt": 0,
            "pid": 7,
            "start_ticks": 9,
            "uid": 1000,
            "frames": 2400,
            "source_bound_to_game": true,
            "dropped_frames": 0,
            "unexplained_gaps": 0,
            "source_healthy": true,
            "snapshots": 3,
            "source_epochs": 1,
            "frame_seconds": [[100, 800], [101, 800], [102, 800]],
            "frame_seconds_truncated": false,
            "competing_targets": 0,
            "clock_alignment_ns": 1000,
            "frame_verdict": "Eligible"
        }],
        "completed_attempts": [0],
        "completed_processes": [{
            "slot": 0,
            "pid": 7,
            "start_ticks": 9,
            "uid": 1000,
            "started_unix": 100,
            "completed_unix": 103
        }],
        "report": null
    });
    let copy = build(
        &[(
            "proton-comparison.json",
            serde_json::to_vec(&json!({
                "note": "in funnel mode the comparison is in the verified child reports; the flat campaign report covers only the flat schedule",
                "flat_campaign_report": null,
                "child_reports": [child.clone()]
            }))
            .unwrap(),
        )],
        &local(),
    )
    .unwrap();
    let exported: Value = serde_json::from_slice(
        &copy
            .iter()
            .find(|(name, _)| name == "proton-comparison.json")
            .unwrap()
            .1,
    )
    .unwrap();
    assert_eq!(
        exported["child_reports"][0]["completed_processes"][0]["pid"],
        "<ID>"
    );
    assert_eq!(
        exported["child_reports"][0]["telemetry_receipts"][0]["uid"],
        "<ID>"
    );

    let mut malformed = child;
    malformed["telemetry_receipts"][0]["private_path"] = json!("/home/user/save");
    assert!(
        build(
            &[(
                "proton-comparison.json",
                serde_json::to_vec(&json!({
                    "note": "in funnel mode the comparison is in the verified child reports; the flat campaign report covers only the flat schedule",
                    "flat_campaign_report": null,
                    "child_reports": [malformed]
                }))
                .unwrap(),
            )],
            &local()
        )
        .is_err()
    );
}

#[test]
fn action_receipt_thread_maps_and_exit_ids_are_redacted_to_bounded_counts() {
    let receipt = produced_receipt();
    let child = json!({
        "study": "ab12",
        "profile": null,
        "stage": null,
        "study_result": null,
        "reconstruction": null,
        "raw_files_verified": null,
        "problem": null,
        "action_receipts": [receipt],
        "action_latency_result": null,
        "prefix_cohort": null,
        "replication": null,
        "telemetry_receipts": null,
        "completed_attempts": [],
        "completed_processes": [],
        "report": null
    });
    let copy = build(
        &[(
            "proton-comparison.json",
            serde_json::to_vec(&json!({
                "note": "in funnel mode the comparison is in the verified child reports; the flat campaign report covers only the flat schedule",
                "flat_campaign_report": null,
                "child_reports": [child]
            }))
            .unwrap(),
        )],
        &local(),
    )
    .unwrap();
    let exported: Value = serde_json::from_slice(
        &copy
            .iter()
            .find(|(name, _)| name == "proton-comparison.json")
            .unwrap()
            .1,
    )
    .unwrap();
    // What the copy holds passes the check that refuses it otherwise.
    let bytes = serde_json::to_vec(&exported).unwrap();
    assert!(
        schema_holds("proton-comparison.json", &bytes),
        "{exported:#}"
    );
    let receipt = &exported["child_reports"][0]["action_receipts"][0];
    assert_eq!(receipt["original"]["tasks"]["count"], 2);
    assert_eq!(receipt["original"]["identity"], json!(["<ID>", "<ID>"]));
    assert_eq!(receipt["exited"], json!(["<ID>"]));
    assert_eq!(receipt["applied"]["root_pid"], "<ID>");
    assert_eq!(receipt["applied"]["processes"], json!({ "count": 1 }));
    assert_eq!(receipt["exited_processes"], json!([]));
    assert!(!exported.to_string().contains("4321"));
    assert!(!exported.to_string().contains("987654"));
    assert!(!exported.to_string().contains("user.slice"));
    assert_eq!(receipt["applied"]["cgroup"], "<CGROUP>");
    assert_eq!(receipt["controller_reason"], "ControllerReported");
    assert_eq!(
        receipt["controller_evidence"]["objective"],
        "game_runnable_latency"
    );
    assert_eq!(receipt["controller_evidence"]["outcome"], "regressed");
    assert_eq!(receipt["controller_evidence"]["replays"], true);
    assert!(!exported.to_string().contains("123"));
    assert!(!exported.to_string().contains("124"));
}

#[test]
fn capability_feature_rows_accept_only_frozen_source_factor_and_disposition_codes() {
    let matrix = |disposition: &str| {
        let mut feature_dispositions: Vec<_> =
            crate::autotune::research::features::feature_dispositions()
                .into_iter()
                .map(|(source, factor, disposition)| {
                    json!({
                        "source": format!("{source:?}"),
                        "factor": format!("{factor:?}"),
                        "disposition": disposition
                    })
                })
                .collect();
        let fsr4 = feature_dispositions
            .iter_mut()
            .find(|row| row["source"] == "Ge" && row["factor"] == "Fsr4")
            .unwrap();
        fsr4["disposition"] = disposition.into();
        json!({
            "advanced_cases_3_2": crate::autotune::research::crosswalk::advanced_cases::matrix(&[], &json!({})),
            "cell_status": crate::autotune::research::crosswalk::cell_status::grid(&[], &serde_json::Value::Null),
            "child_studies": [],
            "effective_graphics": {
                "confirmed": 0, "contradicted": 0, "unproven": 0, "not_specified": 0,
                "all_resolutions_confirmed": false,
                "note": "unproven means the game's own result did not report the rendered resolution; it is never assumed to match"
            },
            "feature_dispositions": feature_dispositions,
            "feature_controls": crate::autotune::research::final_bundle::feature::controls(),
            "native_setting_values": [],
            "integration_coverage": crate::autotune::research::final_bundle::integration_matrix()
        })
    };
    assert!(
        build(
            &[(
                "capability-matrix.json",
                serde_json::to_vec(&matrix("ControlAvailableNotFunctionallyProven")).unwrap()
            )],
            &local()
        )
        .is_ok()
    );
    assert!(
        build(
            &[(
                "capability-matrix.json",
                serde_json::to_vec(&matrix("Supported")).unwrap()
            )],
            &local()
        )
        .is_err()
    );

    let mut leaking = matrix("ControlAvailableNotFunctionallyProven");
    leaking["advanced_cases_3_2"]["rows"][12]["why"] =
        json!("private diagnostic in /home/playerone");
    assert!(
        build(
            &[(
                "capability-matrix.json",
                serde_json::to_vec(&leaking).unwrap()
            )],
            &local()
        )
        .is_err()
    );
}

#[test]
fn capability_matrix_rejects_tampered_control_values_and_invalid_native_modes() {
    let files = full_bundle();
    let (_, bytes) = files
        .iter()
        .find(|(name, _)| *name == "capability-matrix.json")
        .unwrap();
    let valid: Value = serde_json::from_slice(bytes).unwrap();
    assert!(schema_holds("capability-matrix.json", bytes));

    let mut changed_control = valid.clone();
    let row = changed_control["feature_controls"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|row| row["source"] == "Ge" && row["factor"] == "Fsr4")
        .unwrap();
    row["on_values"]["PROTON_FSR4_UPGRADE"] = "4.1.2".into();
    assert!(!schema_holds(
        "capability-matrix.json",
        &serde_json::to_vec(&changed_control).unwrap()
    ));

    let mut changed_graphics = valid.clone();
    changed_graphics["effective_graphics"]["confirmed"] = "unknown".into();
    assert!(!schema_holds(
        "capability-matrix.json",
        &serde_json::to_vec(&changed_graphics).unwrap()
    ));

    let mut native = valid;
    native["native_setting_values"] = json!([{
        "factor": "native_frame_generation",
        "value": "On",
        "mode": { "option": "FSR3", "value": "Balanced" }
    }]);
    assert!(!schema_holds(
        "capability-matrix.json",
        &serde_json::to_vec(&native).unwrap()
    ));
}

/// A receipt as the gate itself writes it, so the export is held to what production produces.
fn produced_receipt() -> Value {
    use crate::autotune::research::{
        ResearchAction,
        action_child::ChildTarget,
        action_gate::{ActionReceipt, GateEvidence, KernelState, ProcessKernelState},
    };
    let state = |tasks: &[u32]| {
        KernelState {
        root_pid: Some(4321),
        cpus_allowed: "0-3".into(),
        cgroup: "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-steam-4321.scope".into(),
        tasks: tasks.iter().map(|tid| (*tid, "0-3".to_owned())).collect(),
        processes: [(
            4321,
            ProcessKernelState {
                parent_pid: 4320,
                start_ticks: 987_654,
                uid: 1000,
                cgroup: "0::/user.slice/user-1000.slice/user@1000.service/app.slice/app-steam-4321.scope".into(),
            },
        )]
        .into(),
        identity: Some((88, 1000)),
    }
    };
    let receipt = ActionReceipt {
        transaction: None,
        action: ResearchAction::CpuAffinityProfile,
        target: ChildTarget {
            pid: stutter_core::ids::Pid::new(7),
            start_ticks: 9,
            uid: 1000,
        },
        original: state(&[123, 124]),
        applied: state(&[123, 124]),
        restored: state(&[123]),
        permitted_unix: 100,
        applied_unix: 101,
        settled_unix: 102,
        applied_clock: None,
        settled_clock: None,
        measured: None,
        measure_from_clock: None,
        measure_until_clock: None,
        ended: Some((
            "reverted".into(),
            "private diagnostic path /home/alice/state".into(),
            serde_json::to_value(
                crate::autotune::research::evidence_producers::controller_evidence((
                    4_000_000, 8_000_000,
                )),
            )
            .unwrap(),
        )),
        peak_tokens: 1,
    };
    GateEvidence {
        settled: Vec::new(),
        clean: true,
        receipts: vec![receipt],
        kernel_state_proven: true,
        superseded_externally: false,
    }
    .receipts_json()[0]
        .clone()
}
