use super::*;

const NOW: u64 = 5_000_000;
const ME: &str = "aa";

fn me() -> String {
    ME.repeat(32)
}

#[test]
fn the_campaign_freezes_dedicated_non_scientific_fault_slots_and_reserves_them() {
    let mut intent = crate::autotune::research::tests::intent();
    intent.long_attempt_seconds = Some(1_200);
    intent.max_attempts = intent.max_attempts.max(2);
    intent.max_active_seconds = intent.max_active_seconds.max(2_700);
    intent.long_work_unit = Some(crate::autotune::research::long_session::LongWorkUnit {
        id: "fixture-route".into(),
        duration_seconds: 1_200,
        definition_sha256: "ab".repeat(32),
        route_sha256: "cd".repeat(32),
        script_sha256: "ef".repeat(32),
        helper_sha256: Some("12".repeat(32)),
        destination_sha256: None,
        scene: Some(crate::autotune::research::scene_witness::SceneContract {
            provider: "fixture".into(),
            scene_sha256: "34".repeat(32),
            route_markers: vec!["marker".into()],
            load_deadline_seconds: 120,
            max_silence_seconds: 60,
            max_progress_gap_seconds: 600,
        }),
    });
    intent.max_evidence_bytes = intent
        .max_evidence_bytes
        .max(OBLIGATION_EVIDENCE_RESERVE_BYTES * 10);
    let plan = ObligationPlanV1::for_intent(&intent).unwrap();
    assert_eq!(plan.schema, 1);
    assert_eq!(plan.intent_sha256, intent.digest().unwrap());
    assert_eq!(plan.boot_id, intent.boot_id);
    assert_eq!(plan.obligations.len(), REQUIRED_CLASSES.len());
    for (index, class) in REQUIRED_CLASSES.iter().enumerate() {
        assert_eq!(plan.obligations[index].case_id, *class);
    }
    for class in [
        "launch_cancellation_bounded",
        "focus_interruption_cancels_and_restores",
    ] {
        let slot = plan
            .obligations
            .iter()
            .find(|one| one.case_id == class)
            .unwrap();
        assert_eq!(slot.disposition, ObligationDisposition::DedicatedLongSlot);
        assert_eq!(slot.reserved_attempts, 1);
        assert_eq!(slot.reserved_active_seconds, 1_200);
        assert!(slot.execution_point.contains("outside all scientific arms"));
    }
    assert_eq!(plan.reserved_attempts, 2);
    assert_eq!(plan.reserved_active_seconds, 2_400);
    assert_eq!(plan.reserved_settlement_seconds, CANCEL_BOUND_SECONDS * 2);
    assert_eq!(
        plan.scientific_active_seconds(&intent),
        intent.max_active_seconds - 2_700
    );
    assert_eq!(
        plan.scientific_attempt_limit(&intent),
        intent.max_attempts - 2
    );
    assert_eq!(
        plan.scientific_evidence_bytes(&intent),
        intent.max_evidence_bytes - OBLIGATION_EVIDENCE_RESERVE_BYTES * 10
    );

    let mut no_long_unit = intent.clone();
    no_long_unit.long_work_unit = None;
    let unavailable = ObligationPlanV1::for_intent(&no_long_unit).unwrap();
    assert!(unavailable.obligations.iter().any(|one| {
        one.case_id == "focus_interruption_cancels_and_restores"
            && one.disposition == ObligationDisposition::BlockedNoComparableLongWorkUnit
    }));

    let mut no_settlement_room = intent.clone();
    no_settlement_room.max_active_seconds = 2_600;
    let deferred = ObligationPlanV1::for_intent(&no_settlement_room).unwrap();
    assert!(deferred.obligations.iter().any(|one| {
        one.case_id == "launch_cancellation_bounded"
            && one.disposition == ObligationDisposition::DeferredBudget
    }));

    intent.long_attempt_seconds = None;
    intent.long_work_unit = None;
    let blocked = ObligationPlanV1::for_intent(&intent).unwrap();
    for class in [
        "launch_cancellation_bounded",
        "focus_interruption_cancels_and_restores",
    ] {
        let slot = blocked
            .obligations
            .iter()
            .find(|one| one.case_id == class)
            .unwrap();
        assert_eq!(
            slot.disposition,
            ObligationDisposition::BlockedNoLongAttemptAuthorization
        );
        assert_eq!(slot.reserved_attempts, 0);
        assert_eq!(slot.reserved_active_seconds, 0);
    }
}

fn bound() -> CampaignBinding {
    CampaignBinding {
        intent_sha256: "1".repeat(64),
        boot_id: "00000000-0000-0000-0000-000000000001".into(),
        obligation_plan_sha256: "2".repeat(64),
    }
}

fn physical(class: &str) -> FaultCase {
    FaultCase {
        class: class.to_owned(),
        mode: Mode::Physical,
        outcome: Outcome::Passed,
        evidence_sha256: "ab".repeat(32),
        observed_unix: NOW - 200,
        attempt: Some(AttemptRef {
            funnel_study_sha256: "3".repeat(64),
            slot_index: Some(0),
            attempt: Some(0),
            launch_request_sha256: None,
        }),
    }
}

fn complete() -> FaultMatrixReceipt {
    FaultMatrixReceipt {
        schema: 2,
        binary_sha256: me(),
        campaign: Some(bound()),
        captured_unix: NOW - 100,
        cases: REQUIRED_CLASSES
            .iter()
            .map(|c| {
                let mut case = physical(c);
                if DESTRUCTIVE_CLASSES.contains(c) {
                    case.mode = Mode::Fixture;
                    case.attempt = None;
                }
                case
            })
            .collect(),
    }
}

#[test]
fn a_complete_matrix_for_this_binary_attests() {
    assert_eq!(attested(&complete(), &me(), NOW, &bound()), Ok(()));
}

#[test]
fn fixtures_never_count_and_every_other_gap_has_its_own_refusal() {
    let refused = |edit: &dyn Fn(&mut FaultMatrixReceipt), expected: &'static str| {
        let mut bad = complete();
        edit(&mut bad);
        assert_eq!(attested(&bad, &me(), NOW, &bound()), Err(expected));
    };
    refused(&|r| r.schema = 1, "FaultMatrixSchemaUnsupported");
    // A receipt of another campaign (any one of its intent, boot or obligation plan), or of none, is not this campaign's.
    refused(
        &|r| r.campaign.as_mut().unwrap().intent_sha256 = "9".repeat(64),
        "FaultMatrixForAnotherCampaign",
    );
    refused(
        &|r| r.campaign.as_mut().unwrap().boot_id = "00000000-0000-0000-0000-000000000002".into(),
        "FaultMatrixForAnotherCampaign",
    );
    refused(
        &|r| r.campaign.as_mut().unwrap().obligation_plan_sha256 = "9".repeat(64),
        "FaultMatrixForAnotherCampaign",
    );
    refused(&|r| r.campaign = None, "FaultMatrixForAnotherCampaign");
    // A benign case that names no attempt was observed in none.
    refused(
        &|r| r.cases[0].attempt = None,
        "FaultCaseWithoutAttemptBinding",
    );
    refused(
        &|r| r.binary_sha256 = "bb".repeat(32),
        "FaultMatrixForAnotherBinary",
    );
    refused(
        &|r| r.captured_unix = NOW - MAX_AGE_SECONDS - 1,
        "FaultMatrixNotFresh",
    );
    refused(&|r| r.captured_unix = NOW + 3600, "FaultMatrixNotFresh");
    // A class proven only by a simulated fault is not a physical pass.
    refused(
        &|r| r.cases[0].mode = Mode::Fixture,
        "FaultClassOnlyFixtureTested",
    );
    // A missing class, and a class run twice (the second could be hiding the first).
    refused(&|r| drop(r.cases.pop()), "FaultClassMissingOrDuplicated");
    refused(
        &|r| {
            let again = r.cases[2].clone();
            r.cases.push(again);
        },
        "FaultClassMissingOrDuplicated",
    );
    refused(&|r| r.cases.clear(), "FaultClassMissingOrDuplicated");
    refused(
        &|r| r.cases.push(physical("extra_probe")),
        "FaultClassMissingOrDuplicated",
    );
    // A failed case blocks even when every required class has a passing one.
    refused(
        &|r| {
            let mut failed = physical("extra_probe");
            failed.outcome = Outcome::Failed;
            r.cases.push(failed);
        },
        "FaultCaseFailed",
    );
    refused(
        &|r| r.cases[3].evidence_sha256 = "not-a-digest".into(),
        "FaultCaseWithoutEvidence",
    );
    // A case that claims to have been observed after the receipt was taken.
    refused(&|r| r.cases[1].observed_unix = NOW, "FaultCaseAfterReceipt");
    refused(
        &|r| r.cases[1].observed_unix = NOW - MAX_AGE_SECONDS - 1,
        "FaultCaseNotFresh",
    );
    // Another binary's matrix says nothing about the one verifying.
    assert_eq!(
        attested(&complete(), &"cc".repeat(32), NOW, &bound()),
        Err("FaultMatrixForAnotherBinary")
    );
}

#[test]
fn destructive_faults_are_proven_by_fixtures_and_never_by_injecting_them_into_the_real_game() {
    // The complete matrix already holds fixtures for exactly the destructive classes.
    let matrix = complete();
    assert!(
        matrix
            .cases
            .iter()
            .filter(|case| DESTRUCTIVE_CLASSES.contains(&case.class.as_str()))
            .all(|case| case.mode == Mode::Fixture)
    );
    assert_eq!(attested(&matrix, &me(), NOW, &bound()), Ok(()));
    // Injecting one for real is refused rather than counted, whatever it showed.
    let mut injected = complete();
    let index = injected
        .cases
        .iter()
        .position(|case| case.class == "gpu_health_halt_settles")
        .unwrap();
    injected.cases[index].mode = Mode::Physical;
    assert_eq!(
        attested(&injected, &me(), NOW, &bound()),
        Err("DestructiveFaultInjectedPhysically")
    );
}

#[test]
fn the_gate_reads_the_newest_receipt_and_without_one_says_so() {
    use std::os::unix::fs::PermissionsExt;
    let study = tempfile::tempdir().unwrap();
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Err("NoFaultMatrixReceipt")
    );
    let write = |name: &str, receipt: &FaultMatrixReceipt| {
        let mut receipt = receipt.clone();
        seal_evidence(study.path(), &mut receipt);
        let receipt = &receipt;
        let path = study.path().join(name);
        std::fs::write(&path, serde_json::to_vec(receipt).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let own = |n: u32| format!("{}{n}.json", bound().file_prefix());
    write(&own(1), &complete());
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Ok(())
    );
    // A newer receipt withdraws it when it no longer attests.
    let mut newer = complete();
    newer.captured_unix = NOW - 10;
    newer.cases[0].mode = Mode::Fixture;
    write(&own(2), &newer);
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Err("FaultClassOnlyFixtureTested")
    );
    // A present file that is not a receipt is corrupt evidence: it is named, never skipped for an older pass.
    std::fs::write(study.path().join(own(3)), b"{").unwrap();
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Err("FaultMatrixInvalid")
    );
}

/// Write each case's raw record beside the receipt and point the case at it by its real digest.
fn seal_evidence(study: &Path, receipt: &mut FaultMatrixReceipt) {
    let dir = study.join(EVIDENCE_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    for case in &mut receipt.cases {
        let record = serde_json::json!({
            "class": case.class,
            "mode": if case.mode == Mode::Fixture { "fixture" } else { "physical" },
            "outcome": if case.outcome == Outcome::Passed { "passed" } else { "failed" },
            "binary_sha256": receipt.binary_sha256,
            "detail": super::semantics::passing_detail(&case.class),
        });
        let bytes = serde_json::to_vec(&record).unwrap();
        case.evidence_sha256 = stutter_core::hash::sha256_hex(&bytes);
        std::fs::write(dir.join(format!("{}.json", case.evidence_sha256)), bytes).unwrap();
    }
}

#[test]
fn every_case_must_name_a_real_unmodified_correctly_classified_unshared_record() {
    let study = tempfile::tempdir().unwrap();
    let mut receipt = complete();
    seal_evidence(study.path(), &mut receipt);
    assert_eq!(artifacts_verified(&receipt, study.path()), Ok(()));
    let file = |case: &FaultCase| {
        study
            .path()
            .join(EVIDENCE_DIR)
            .join(format!("{}.json", case.evidence_sha256))
    };

    // Modified after the digest was recorded.
    std::fs::write(file(&receipt.cases[0]), b"{}").unwrap();
    assert_eq!(
        artifacts_verified(&receipt, study.path()),
        Err("FaultEvidenceModified")
    );
    // Missing.
    std::fs::remove_file(file(&receipt.cases[0])).unwrap();
    assert_eq!(
        artifacts_verified(&receipt, study.path()),
        Err("FaultEvidenceMissing")
    );
    // A record that describes another class, however well it hashes.
    let mut wrong = complete();
    seal_evidence(study.path(), &mut wrong);
    let (first, second) = (wrong.cases[0].clone(), wrong.cases[1].clone());
    wrong.cases[0].evidence_sha256 = second.evidence_sha256.clone();
    wrong.cases[1].evidence_sha256 = first.evidence_sha256.clone();
    assert_eq!(
        artifacts_verified(&wrong, study.path()),
        Err("FaultEvidenceMisclassified")
    );
    // One record standing for two cases.
    let mut shared = complete();
    seal_evidence(study.path(), &mut shared);
    shared.cases[1].evidence_sha256 = shared.cases[0].evidence_sha256.clone();
    assert_eq!(
        artifacts_verified(&shared, study.path()),
        Err("FaultEvidenceShared")
    );
    // A link in place of the record.
    let mut linked = complete();
    seal_evidence(study.path(), &mut linked);
    let target = file(&linked.cases[2]);
    let moved = study.path().join("moved");
    std::fs::rename(&target, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &target).unwrap();
    assert_eq!(
        artifacts_verified(&linked, study.path()),
        Err("FaultEvidenceUnusable")
    );
}

/// Every destructive class is proven by a named fixture, and that fixture exists: a mapping to a renamed or removed test
/// would leave a class with no proof while the receipt still named one.
#[test]
fn every_destructive_class_names_a_fixture_test_that_exists() {
    let classes: Vec<&str> = FIXTURE_TESTS.iter().map(|(class, _)| *class).collect();
    let mut expected: Vec<&str> = DESTRUCTIVE_CLASSES.to_vec();
    expected.sort_unstable();
    let mut named = classes.clone();
    named.sort_unstable();
    assert_eq!(named, expected, "exactly the destructive classes");
    // Every named test is defined, once, in the crate's own sources.
    fn sources(dir: &std::path::Path, out: &mut String) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                sources(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push_str(&std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    let mut all = String::new();
    sources(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut all,
    );
    for (class, test) in FIXTURE_TESTS {
        let defined = all.matches(&format!("fn {test}(")).count();
        assert_eq!(defined, 1, "{class}: `{test}` must be defined exactly once");
    }
}

#[test]
fn another_campaigns_or_an_unbound_receipt_for_the_same_binary_never_fills_this_campaigns_matrix() {
    use std::os::unix::fs::PermissionsExt;
    let study = tempfile::tempdir().unwrap();
    let put = |name: String, receipt: &FaultMatrixReceipt| {
        let mut receipt = receipt.clone();
        seal_evidence(study.path(), &mut receipt);
        let path = study.path().join(name);
        std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    // A complete, fresh matrix of the same binary belongs to a campaign that is not this one.
    let other = CampaignBinding {
        intent_sha256: "7".repeat(64),
        ..bound()
    };
    let mut foreign = complete();
    foreign.campaign = Some(other.clone());
    put(format!("{}1.json", other.file_prefix()), &foreign);
    // So does one an earlier schema left under the old, campaign-less name, and one that lies about whose it is.
    let mut legacy = complete();
    legacy.schema = 1;
    legacy.campaign = None;
    put("fault-matrix-1.json".into(), &legacy);
    put(format!("{}2.json", other.file_prefix()), &complete());
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Err("NoFaultMatrixReceipt"),
        "no receipt of this campaign exists, whatever else is beside the study"
    );
    // A foreign file placed under this campaign's own name still names the other campaign.
    put(format!("{}3.json", bound().file_prefix()), &foreign);
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Err("FaultMatrixForAnotherCampaign")
    );
    // Its own receipt, once present and newer, is the one that stands.
    let mut mine = complete();
    mine.captured_unix = NOW - 10;
    put(format!("{}4.json", bound().file_prefix()), &mine);
    assert_eq!(
        gate_status_structure(study.path(), &me(), NOW, &bound()),
        Ok(())
    );
}
