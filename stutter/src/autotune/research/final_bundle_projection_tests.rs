use super::*;

#[test]
fn the_capability_matrix_distinguishes_the_feature_dispositions_and_proves_none() {
    let files: std::collections::BTreeMap<_, _> =
        build(&typed_report(), &response()).into_iter().collect();
    let matrix: Value = serde_json::from_slice(&files["capability-matrix.json"]).unwrap();
    let rows = matrix["feature_dispositions"].as_array().unwrap();
    assert_eq!(rows.len(), 60);
    let kinds: std::collections::BTreeSet<_> = rows
        .iter()
        .filter_map(|row| row["disposition"].as_str())
        .collect();
    assert!(kinds.contains("NotApplicable") && kinds.contains("Unavailable"));
    assert!(kinds.contains("ControlAvailableNotFunctionallyProven"));
    assert!(!kinds.contains("FunctionallyProven"));
    let controls = matrix["feature_controls"].as_array().unwrap();
    assert_eq!(controls.len(), 60);
    let em_fsr4 = controls
        .iter()
        .find(|row| row["source"] == "Em" && row["factor"] == "Fsr4")
        .unwrap();
    assert_eq!(em_fsr4["state"], "blocked");
    assert_eq!(em_fsr4["blocker"], "NoEnvironmentControl");
    assert_eq!(em_fsr4["backend_path"], "EmShippedReplacement");
    let ge_fsr4 = controls
        .iter()
        .find(|row| row["source"] == "Ge" && row["factor"] == "Fsr4")
        .unwrap();
    assert_eq!(ge_fsr4["on_values"]["PROTON_FSR4_UPGRADE"], "4.1.1");
    assert_eq!(ge_fsr4["off_values"], json!({}));
    assert_eq!(ge_fsr4["backend_path"], "GeDynamicUpgradeHashUnattested");
}

#[test]
fn native_setting_value_and_quality_mode_are_kept_as_one_identity() {
    let mut response = response();
    response["native_setting_values"] = json!([{
        "factor": "native_upscaler",
        "value": "FSR3",
        "mode": { "option": "FSR3", "value": "Balanced" }
    }]);
    let files: std::collections::BTreeMap<_, _> =
        build(&typed_report(), &response).into_iter().collect();
    let matrix: Value = serde_json::from_slice(&files["capability-matrix.json"]).unwrap();
    assert_eq!(matrix["native_setting_values"][0]["value"], "FSR3");
    assert_eq!(
        matrix["native_setting_values"][0]["mode"]["value"],
        "Balanced"
    );
}

#[test]
fn the_redacted_matrix_and_integrity_index_keep_only_bounded_study_and_raw_verification_facts() {
    let mut private = response();
    private["raw_native_files"]["detail"]["problems"] = json!([{
        "slot_index": 2,
        "reason": "cannot read /home/private/Steam/result.json"
    }]);
    let files: std::collections::BTreeMap<_, _> =
        build(&typed_report(), &private).into_iter().collect();
    let matrix: Value = serde_json::from_slice(&files["capability-matrix.json"]).unwrap();
    assert_eq!(matrix["child_studies"].as_array().unwrap().len(), 3);
    assert!(matrix["child_studies"][0].get("reason").is_some());
    assert!(matrix["child_studies"][0].get("min_attempts").is_none());
    let integrity: Value = serde_json::from_slice(&files["source-integrity.json"]).unwrap();
    assert_eq!(
        integrity["raw_native_files"]["detail"]["problems"][0]["reason"],
        "EvidenceUnavailable"
    );
    assert_eq!(
        integrity["raw_native_files"]["detail"]["problems"][0]["slot_index"],
        2
    );
    assert_eq!(integrity["intent_sha256"].as_str().unwrap().len(), 64);
}

#[test]
fn the_sealed_cooldown_reaches_the_report_and_the_restore_proof_and_absence_says_unknown() {
    use crate::autotune::research::final_bundle::feature::{allowlist, answers};
    let mut sealed = response();
    sealed["controller_cooldown"] = json!({
        "captured_unix_seconds": 100, "controller_remaining_seconds": 90, "held_remaining_seconds": null,
        "actions_cooling": 2, "longest_action_remaining_seconds": 60, "outstanding_root_tokens": 0 });
    let mut invented = response();
    invented["controller_cooldown"] = json!({ "note": "none" });
    for (response, carried, said) in [
        (
            sealed,
            true,
            "controller 90 s, memory hold none; 2 action(s) in a timed cooldown, longest 60 s",
        ),
        (
            response(),
            false,
            "was not sealed for this campaign and is unknown here",
        ),
        (
            invented,
            false,
            "was not sealed for this campaign and is unknown here",
        ),
    ] {
        let files: std::collections::BTreeMap<_, _> =
            build(&typed_report(), &response).into_iter().collect();
        let proof: Value = serde_json::from_slice(&files["restore-proof.json"]).unwrap();
        assert_eq!(!proof["controller_cooldown"].is_null(), carried, "{proof}");
        // Unknown is null, never the zero the requirement asks for.
        assert_eq!(proof["outstanding_root_tokens"] == 0, carried, "{proof}");
        assert_eq!(proof["outstanding_root_tokens"].is_null(), !carried);
        assert!(
            allowlist::typed_projection_holds("restore-proof.json", &proof),
            "{proof}"
        );
        let text = answers::section(&response);
        assert!(text.contains(said), "{text}");
    }
}

#[test]
fn advanced_case_rows_reject_substituted_reasons_and_inconsistent_build_lists() {
    let files: std::collections::BTreeMap<_, _> =
        build(&typed_report(), &response()).into_iter().collect();
    let mut matrix: Value = serde_json::from_slice(&files["capability-matrix.json"]).unwrap();

    matrix["advanced_cases_3_2"]["rows"][12]["why"] = "arbitrary explanation".into();
    assert!(
        !crate::autotune::research::final_bundle::feature::allowlist::typed_projection_holds(
            "capability-matrix.json",
            &matrix,
        )
    );

    let mut matrix: Value = serde_json::from_slice(&files["capability-matrix.json"]).unwrap();
    matrix["advanced_cases_3_2"]["rows"][0]["builds_not_studied"] = json!([]);
    assert!(
        !crate::autotune::research::final_bundle::feature::allowlist::typed_projection_holds(
            "capability-matrix.json",
            &matrix,
        )
    );
}
