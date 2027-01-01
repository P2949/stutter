use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::autotune::research::{ProtonSource, report::ResearchReportV1};

#[test]
fn a_completed_receipt_requires_its_prepared_decision_report_and_bundle() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let report = ResearchReportV1 {
        schema_version: 1,
        intent_sha256: "a".repeat(64),
        attempts_scheduled: 0,
        attempts_sealed: 0,
        attempts_completed: 0,
        unqualified_evidence: Vec::new(),
        failures: Vec::new(),
        control: ProtonSource::ValveStable,
        arms: Vec::new(),
        primary_metric: None,
        treatment: None,
        gpu_load: None,
    };
    let report_bytes = serde_json::to_vec(&report).unwrap();
    write_identical(&dir, uid, "report.json", &report_bytes).unwrap();
    let gates: Vec<_> = (0..10)
        .map(|n| serde_json::json!({"gate": format!("G{n}"), "accepted": true, "blockers": []}))
        .collect();
    let verdict = serde_json::json!({
        "reconstruction_passed": true, "raw_files_verified": true,
        "loaded_runtime_qualified": true, "child_studies_qualified": true,
        "child_reports_verified": true, "restoration_verified": true,
        "final_gate_qualified": true, "disposition": "Qualified", "gates": gates,
        "historical_evidence_qualified": true, "historical_notes": [],
        "qualification_scope": "QualifiedEndToEnd",
    });
    let prepared = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "intent_sha256": report.intent_sha256,
        "report_sha256": stutter_core::hash::sha256_hex(&report_bytes),
        "target_phase": "completed", "verdict": verdict,
    }))
    .unwrap();
    write_identical(&dir, uid, "finalization-prepared.json", &prepared).unwrap();
    let response = serde_json::json!({"intent_sha256": report.intent_sha256, "verdict": verdict});
    let bundle = crate::autotune::research::final_bundle::write(
        &dir,
        &serde_json::to_value(&report).unwrap(),
        &response,
    )
    .unwrap();
    let receipt = serde_json::to_vec(&serde_json::json!({
        "schema": 1, "intent_sha256": report.intent_sha256,
        "prepared_sha256": stutter_core::hash::sha256_hex(&prepared),
        "terminal_phase": "completed", "bundle": bundle, "verdict": verdict,
    }))
    .unwrap();
    write_identical(&dir, uid, "finalization-verified.json", &receipt).unwrap();
    verify_completed_receipt(&dir, uid, &report).unwrap();
    std::fs::write(
        root.path().join(&bundle).join("verify-result.json"),
        b"{}\n",
    )
    .unwrap();
    assert!(verify_completed_receipt(&dir, uid, &report).is_err());
}

/// A recovered completion keeps the scope its decision recorded.
#[test]
fn a_recorded_scope_is_the_recovered_completion_code() {
    let code = |scope: serde_json::Value| {
        recorded_code(&serde_json::json!({ "qualification_scope": scope }))
    };
    assert_eq!(
        code("QualifiedWithExcludedOptionalFeatures".into()),
        "QualifiedWithExcludedOptionalFeatures"
    );
    assert_eq!(code(serde_json::Value::Null), "QualifiedScopeUnrecorded");
}

/// A52-01: a restriction that could not be taken off holds the campaign's end until it is, and then lets it go.
#[test]
fn an_unsettled_confinement_blocks_until_a_later_look_settles_it() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let digest = "a".repeat(64);
    let studies = tempfile::tempdir().unwrap();
    let study = studies.path().to_path_buf();
    let campaign = study.join(&digest[..16]);
    std::fs::create_dir_all(&campaign).unwrap();
    let record = campaign.join(crate::autotune::research::diagnosis_confine::RECORD_FILE);
    std::fs::write(&record, b"{}").unwrap();
    let mut coordinator =
        ResearchCoordinator::new(Some(root.path().to_path_buf()), None, "BlockedSteamLogin");
    coordinator.study_dir = Some(study);
    coordinator.terminal = Some(TerminalCampaign {
        phase: ResearchPhase::Aborted,
        intent_sha256: digest,
        code: "Cancelled",
        report_persisted: None,
        finalization_verified: None,
        primary_cause: None,
    });
    assert!(!coordinator.settle_confinement());
    assert_eq!(
        coordinator.storage_blocker,
        Some("BlockedConfinementUnsettled")
    );
    assert!(coordinator.finalization_due());
    assert!(coordinator.owns_action_slot());
    coordinator.drive_finalization(1);
    assert_eq!(
        coordinator.storage_blocker,
        Some("BlockedConfinementUnsettled")
    );
    std::fs::remove_file(record).unwrap();
    coordinator.drive_finalization(2);
    assert_eq!(coordinator.storage_blocker, None);
    assert!(!coordinator.finalization_due());
}
