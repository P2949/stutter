use super::*;
use crate::autotune::research::{AttemptOutcome, AttemptRecord, ProtonSource};

fn record(index: u32, outcome: AttemptOutcome) -> AttemptRecord {
    AttemptRecord {
        slot: crate::autotune::research::AttemptSlot {
            study_sha256: "a".repeat(64),
            context_sha256: "b".repeat(64),
            index,
            arm: ProtonSource::ValveStable,
            attempt: 0,
        },
        outcome,
    }
}

fn failure(code: &str) -> AttemptOutcome {
    AttemptOutcome::Failed { code: code.into() }
}

#[test]
fn every_failed_attempt_is_listed_with_the_plans_name_where_it_has_one() {
    let records = [
        record(
            0,
            AttemptOutcome::Completed {
                evidence_sha256: "c".repeat(64),
            },
        ),
        record(1, failure("BlockedGameUpdate")),
        record(2, failure("SomethingElse")),
    ];
    let listed: Vec<_> = failed(&records)
        .into_iter()
        .map(|item| (item.slot_index, item.code, item.failure_code))
        .collect();
    assert_eq!(
        listed,
        [
            (1, "BlockedGameUpdate".into(), Some("GameUpdated".into())),
            (2, "SomethingElse".into(), None),
        ]
    );
}

#[test]
fn a_source_identity_block_is_not_called_a_proton_update() {
    assert_eq!(plan_code("BlockedSourceIdentity"), None);
    assert_eq!(
        plan_code("GameBuildChanged").as_deref(),
        Some("GameUpdated")
    );
    assert_eq!(
        plan_code("ProtonIdentityChanged").as_deref(),
        Some("ProtonUpdated")
    );
}

#[test]
fn a_bundle_lists_codes_from_attempts_reasons_and_gates_once_and_no_free_text() {
    let report = json!({ "failures": [{ "code": "BlockedGameUpdate" }] });
    let children = [json!({ "report": { "failures": [{ "code": "BlockedGameUpdate" }] } })];
    let study = json!({ "reason": "BlockedHostIdentity: /home/someone/secret" });
    let prose = json!({ "reason": "something went wrong: /home/someone" });
    let name = json!({ "reason": "Alice: left" });
    let unlisted = json!({ "reason": "UnprovenContext" });
    let verdict = json!({ "gates": [{ "blockers": ["GameExecutableChanged", "/home/x"] }] });
    let studies = [&study, &prose, &name, &unlisted];
    let codes = Value::Array(bundle_codes(&report, &children, &studies, &verdict));
    assert_eq!(
        codes,
        json!([
            { "code": "BlockedGameUpdate", "failure_code": "GameUpdated" },
            { "code": "BlockedHostIdentity", "failure_code": null },
            { "code": "GameExecutableChanged", "failure_code": "GameUpdated" },
            { "code": "UnprovenContext", "failure_code": null },
        ])
    );
    assert!(codes_are_typed(&codes));
    assert!(!codes_are_typed(
        &json!([{ "code": "BlockedGameUpdate", "failure_code": "ProtonUpdated" }])
    ));
    assert!(!codes_are_typed(
        &json!([{ "code": "/home/x", "failure_code": null }])
    ));
}

#[test]
fn every_code_an_attempt_or_launch_can_be_sealed_with_has_an_unblock_condition() {
    for code in [
        "AbortedIntegrity",
        "AuthorizationExpiredBeforeLaunch",
        "BlockedGameInstallation",
        "BlockedGameUpdate",
        "BlockedGpuConfigurationDrifted",
        "DesktopIdleExpired",
        "DispatchIdentityUnverified",
        "EvidenceBudgetExceeded",
        "EvidenceRejected",
        "HistoricalSettled",
        "InstallationNotSettled",
        "InterruptedBeforeDispatch",
        "LaunchRefused",
        "LongSessionClockUnavailable",
        "NoLaunchedAttempt",
        "ProtonIdentityChanged",
        "ResourceExhausted",
        "SafeWindowClosed",
        "ScheduledToolUnavailable",
        "UndeclaredInstrumentation",
    ] {
        assert!(
            super::super::super::final_bundle::is_listed_code(code),
            "{code}"
        );
    }
    assert_eq!(
        crate::autotune::research::final_bundle::leading_code(
            "ProtonIdentityChanged: an installed tool differs"
        ),
        Some("ProtonIdentityChanged")
    );
    assert_eq!(
        crate::autotune::research::final_bundle::leading_code("io error: x"),
        None
    );
}

#[test]
fn a_report_sealed_before_the_list_existed_still_reconstructs() {
    let report = ResearchReportV1 {
        schema_version: SCHEMA_VERSION,
        intent_sha256: String::new(),
        attempts_scheduled: 1,
        attempts_sealed: 1,
        attempts_completed: 0,
        unqualified_evidence: Vec::new(),
        failures: failed(&[record(0, failure("BlockedGameUpdate"))]),
        control: ProtonSource::ValveStable,
        arms: Vec::new(),
        treatment: None,
        primary_metric: None,
        gpu_load: None,
    };
    let old = as_sealed(report.clone(), 2);
    assert_eq!((old.schema_version, old.failures.len()), (2, 0));
    assert_eq!(as_sealed(report.clone(), 3), report);
    assert_eq!(as_sealed(report.clone(), 1), report);
}
