//! The simulated host, hardware, protected-state, deployment and lease facts, and the destructive-fixture assembly of the
//! composed campaign test. Every one is a stand-in; none is physical evidence.

use super::*;

/// G0's hardware input from the real producers over a simulated host: the baseline is recorded before the campaign and the
/// status replays it against the host as read afterwards. Nothing here is physical evidence of the real machine.
pub(super) fn simulated_hardware_status() -> Result<(), &'static str> {
    let host = crate::autotune::research::host_hardware::tests::fake();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "a".repeat(64);
    crate::autotune::research::host_hardware::record_baseline(&host.roots, &study, uid, &campaign)
        .unwrap();
    crate::autotune::research::host_hardware::status(&host.roots, &study, uid, &campaign)
}

/// G2's protected-state input from the real producers over simulated saves: the baseline is fingerprinted before the campaign,
/// the unchanged state is sealed at finalization and the status replays both. Simulated saves, not the player's.
pub(super) fn simulated_protected_state_status() -> Result<(), &'static str> {
    use crate::autotune::research::protected_state as state;
    let steam = state::tests::steam();
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = std::fs::File::open(dir.path()).unwrap();
    let uid = crate::syscall::geteuid();
    let campaign = "b".repeat(64);
    state::record_baseline(&steam.steamapps, &study, uid, &campaign).unwrap();
    state::seal_unchanged(&steam.steamapps, &study, uid, &campaign, 1_000)?;
    state::sealed(&study, uid, &campaign)?;
    state::status(&steam.steamapps, &study, uid, &campaign)
}

/// G8's input from the real producer over a simulated deployment: a healthy two-unit receipt for the verifying build,
/// bound to the campaign source that build froze, read from a study directory. Not a deployment of the real machine.
pub(super) fn simulated_deployment_attested() -> bool {
    use crate::autotune::research::deploy_receipt::{deployment_attested, tests};
    let me = tests::sha(b"verifier");
    let (receipt, _store, _proc) = tests::healthy(b"verifier");
    let study = tempfile::tempdir().unwrap();
    let path = study.path().join("deploy-receipt-1.json");
    std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    deployment_attested(study.path(), &me, Some("b1"), tests::NOW, tests::bound())
}

/// G1's lease input from the real lease over the campaign's own intent: admitted, walked through the product's own API to
/// a terminal phase and inspected read-only afterwards. A simulated lease directory, not the resident service's.
pub(super) fn simulated_lease_facts(
    intent: &crate::autotune::research::ResearchIntentV1,
) -> crate::autotune::research::gate_verdict::LeaseFacts {
    use crate::autotune::research::{
        ResearchPhase,
        lease::{CampaignFacts, CampaignLease},
        lease_inspect,
    };
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let facts = CampaignFacts {
        study_filesystem: None,
        uid: intent.uid,
        boot_id: intent.boot_id.clone(),
        session_id: intent.session_id.clone(),
        study_root: intent.study_root,
        steam_client: intent.steam_client.clone(),
        source_sha256: intent.source_sha256.clone(),
        policy_sha256: intent.policy_sha256.clone(),
        game_executable_sha256: intent.game_executable_sha256.clone(),
        launcher_executable_sha256: intent.launcher_executable_sha256.clone(),
        game_content_sha256: intent.game_content_sha256.clone(),
        display_sha256: intent.display_sha256.clone(),
        build_id: intent.build_id,
        tools: intent.tools.clone(),
        validation_override_present: false,
        mutable_action_present: false,
    };
    let now = intent.issued_unix_seconds + 1;
    let digest = intent.digest().unwrap();
    let mut lease = CampaignLease::create(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        intent.clone(),
        facts,
        now,
        123,
        456,
    )
    .unwrap();
    for phase in [
        ResearchPhase::Preflight,
        ResearchPhase::Prepared,
        ResearchPhase::AwaitSafeWindow,
        ResearchPhase::Restoring,
        ResearchPhase::Completed,
    ] {
        lease.advance(phase, now).unwrap();
    }
    drop(lease);
    let inspection = lease_inspect::inspect(dir.path(), intent.uid).unwrap();
    crate::autotune::research::gate_verdict::LeaseFacts {
        chain_valid: inspection.chain_valid,
        transitions_valid: inspection.transitions_valid,
        header_matches_intent: inspection.header_matches_intent,
        terminal: inspection.terminal,
        for_this_campaign: inspection.intent_sha256 == digest,
        owner_live: inspection.owner_live,
        admission: inspection.admission,
    }
}

/// G6 in the composed fixture, by the plan's own terms: the destructive classes are fixture-only and their fixture receipts are
/// produced and kept, while the benign classes stand on physical probes the fixture never makes. Assembly therefore writes a
/// note, never a matrix, and G6 stays unattested; a fixture is not a physical PASS.
pub(super) fn destructive_fixtures_are_kept_and_the_matrix_stays_unattested(
    campaign: &std::path::Path,
) {
    use crate::autotune::research::fault_matrix::{
        self, DESTRUCTIVE_CLASSES,
        fault_fixtures::{self, FixtureRun},
    };
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let binary = "ab".repeat(32);
    let cases = fault_fixtures::produce(root.path(), &binary, 1_000, |_| {
        Some(FixtureRun {
            passed: true,
            output: "test ... ok".into(),
        })
    })
    .unwrap();
    assert_eq!(cases.len(), DESTRUCTIVE_CLASSES.len());
    assert!(
        !fault_matrix::assembly::assemble_from_campaign(root.path(), campaign, &binary, 1_001)
            .unwrap(),
        "no physical probe was made, so no matrix is assembled"
    );
    let intent: crate::autotune::research::ResearchIntentV1 =
        serde_json::from_slice(&std::fs::read(campaign.join("intent.json")).unwrap()).unwrap();
    assert_eq!(
        fault_matrix::gate_status(
            crate::autotune::research::fault_matrix::Roots {
                receipt: root.path(),
                original: root.path()
            },
            &binary,
            1_002,
            &intent
        ),
        Err("NoFaultMatrixReceipt")
    );
    // Every frozen obligation has exactly one terminal outcome beside the plan: the destructive classes executed from their fixtures,
    // and each benign class the typed reason it was not, never a gap.
    let outcomes_path = campaign.join(fault_matrix::assembly::OUTCOMES_FILE);
    let first = std::fs::read(&outcomes_path).unwrap();
    let outcomes: serde_json::Value = serde_json::from_slice(&first).unwrap();
    let listed = outcomes["obligations"].as_array().unwrap();
    assert_eq!(listed.len(), fault_matrix::REQUIRED_CLASSES.len());
    for entry in listed {
        let class = entry["case_id"].as_str().unwrap();
        if DESTRUCTIVE_CLASSES.contains(&class) {
            assert_eq!(entry["outcome"], "executed", "{class}");
            assert!(entry["evidence_sha256"].is_string());
        } else {
            assert_ne!(entry["outcome"], "executed", "{class}");
            assert!(entry["evidence_sha256"].is_null());
        }
    }
    // A second assembly settles nothing again: the first record stands.
    fault_matrix::assembly::assemble_from_campaign(root.path(), campaign, &binary, 1_003).unwrap();
    assert_eq!(std::fs::read(&outcomes_path).unwrap(), first);
    let note = std::fs::read_dir(root.path())
        .unwrap()
        .filter_map(Result::ok)
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("fault-assembly-")
        })
        .expect("the assembly note");
    let note: serde_json::Value =
        serde_json::from_slice(&std::fs::read(note.path()).unwrap()).unwrap();
    let have: Vec<&str> = note["have"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    for class in DESTRUCTIVE_CLASSES {
        assert!(have.contains(&class), "{class} is kept: {have:?}");
        assert!(!note["missing"].to_string().contains(class));
    }
}
