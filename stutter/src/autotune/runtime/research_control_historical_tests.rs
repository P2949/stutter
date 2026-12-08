use std::sync::Arc;

use super::{send, *};
use crate::autotune::research::lease_inspect::historical::{
    RECEIPT,
    tests::{Now, historical},
};

fn coordinator(
    fx: &crate::autotune::research::lease_inspect::historical::tests::Fixture,
    now: Now,
) -> ResearchCoordinator {
    let mut coordinator = ResearchCoordinator::new(Some(fx.lease_path.clone()), None, "Ready");
    coordinator.set_retire_token_witness(Some(Box::new(|| Ok(0))));
    coordinator.set_study_dir(Some(fx.study.clone()));
    coordinator.set_historical_factory(Some(Arc::new(move |_| Ok(now.witnesses()))));
    coordinator
}

fn settle(coordinator: &mut ResearchCoordinator, at: u64) {
    let job = coordinator
        .prepare_recovery(at)
        .expect("a fenced campaign is recovered");
    coordinator.finish_recovery(job.run());
}

#[test]
fn a_schema_1_campaign_from_an_earlier_boot_settles_then_retires_on_its_receipt() {
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    assert!(send(&mut coordinator, ResearchRequest::Status {}, 150).contains("UnsafeToResume"));
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 150).contains("NoCampaign"));
    settle(&mut coordinator, 200);
    assert!(fx.campaign.join(RECEIPT).exists(), "the receipt is sealed");
    let status = send(&mut coordinator, ResearchRequest::Status {}, 201);
    assert!(status.contains("HistoricalSettled"), "{status}");
    // The campaign is never resumed or re-admitted while it stands; admission needs the retirement first.
    assert!(!coordinator.owns_action_slot());
    assert!(
        coordinator.host_refresh_complete(),
        "the settled campaign needs no host refresh"
    );

    let retired: serde_json::Value =
        serde_json::from_str(&send(&mut coordinator, ResearchRequest::Retire {}, 202)).unwrap();
    assert_eq!(retired["code"], "Retired", "{retired}");
    // Retirement makes the controller need fresh host facts again: the session respawns its refresh (Audit 35).
    assert!(!coordinator.host_refresh_complete());
    let kept = fx
        .lease_path
        .parent()
        .unwrap()
        .join(retired["kept_as"].as_str().unwrap());
    assert!(
        kept.join("event-0004.json").exists() && kept.join("intent.json").exists(),
        "the original chain is kept exactly"
    );
    assert_eq!(std::fs::read_dir(&fx.lease_path).unwrap().count(), 0);
    assert!(
        fx.campaign.join(RECEIPT).exists(),
        "the receipt stays with the study's records"
    );
    let status = send(&mut coordinator, ResearchRequest::Status {}, 203);
    assert!(status.contains("\"idle\""), "{status}");
    // The retired intent can never be admitted again: its archive proves it.
    assert!(
        crate::autotune::research::lease_inspect::campaign_retire::is_retired(
            &fx.lease_path,
            &fx.intent.digest().unwrap()
        )
        .unwrap()
    );
}

#[test]
fn an_unproved_obligation_keeps_the_fence_names_what_is_missing_and_asks_again_later() {
    let fx = historical();
    let mut missing = Now::quiet();
    missing.tokens = None;
    let mut coordinator = coordinator(&fx, missing);
    settle(&mut coordinator, 200);
    assert!(!fx.campaign.join(RECEIPT).exists());
    let status = send(&mut coordinator, ResearchRequest::Status {}, 201);
    assert!(
        status.contains("UnsafeToResume") && status.contains("historical settlement pending"),
        "the fence says what is missing: {status}"
    );
    // The campaign is neither admitted over nor retired while it is unproved, and nothing is hammered.
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 202).contains("NoCampaign"));
    assert!(coordinator.prepare_recovery(203).is_none());
    assert!(fx.lease_path.join("event-0004.json").exists());

    // Once the witness answers (the pause has passed), the same campaign settles.
    coordinator.historical_pending = None;
    coordinator.historical_transient_looks = 0;
    coordinator.set_historical_factory(Some(Arc::new(|_| Ok(Now::quiet().witnesses()))));
    settle(&mut coordinator, 300);
    assert!(fx.campaign.join(RECEIPT).exists());
}

/// Audit 34 section 2: a receipt whose populations still match but whose own claims do not (the decision, the claim status,
/// the unit, the worker basis or the kept witness answers) is refused: each is re-derived from the original records.
#[test]
fn a_receipt_whose_semantic_claims_contradict_its_records_refuses_retirement() {
    use crate::autotune::research::lease_inspect::historical::verify_receipt;
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    settle(&mut coordinator, 200);
    let path = fx.campaign.join(RECEIPT);
    let original = std::fs::read(&path).unwrap();
    let lease = File::from(crate::syscall::open_dir_no_symlinks(&fx.lease_path).unwrap());
    let uid = crate::syscall::geteuid();
    assert!(verify_receipt(&lease, &fx.study, uid).is_ok());
    let mut first: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let decision = first["decision"].as_str().unwrap().to_owned();
    let claimed = first["tickets_claimed"].as_bool().unwrap();
    let forgeries: Vec<(&str, serde_json::Value)> = vec![
        (
            "decision",
            if decision == "InterruptedAfterDispatch" {
                "InterruptedBeforeDispatch"
            } else {
                "InterruptedAfterDispatch"
            }
            .into(),
        ),
        ("tickets_claimed", (!claimed).into()),
        (
            "unit_name",
            "stutter-research-0000000000000000-0-0.service".into(),
        ),
        ("settled_boot_id", "not-a-boot".into()),
        ("present", serde_json::Value::Null),
        (
            "worker",
            serde_json::json!({ "basis": "intent_excludes_mutation", "first_seq": null, "last_seq": null,
                "head_hash": null, "transactions": ["a-transaction"] }),
        ),
    ];
    for (key, value) in forgeries {
        let mut forged = first.clone();
        forged[key] = value;
        std::fs::write(&path, serde_json::to_vec(&forged).unwrap()).unwrap();
        assert!(verify_receipt(&lease, &fx.study, uid).is_err(), "{key}");
    }
    // A witness answer that would not have settled the campaign contradicts the decision.
    first["present"]["outstanding_worker_tokens"] = 1.into();
    std::fs::write(&path, serde_json::to_vec(&first).unwrap()).unwrap();
    assert!(verify_receipt(&lease, &fx.study, uid).is_err());
    std::fs::write(&path, &original).unwrap();
    assert!(verify_receipt(&lease, &fx.study, uid).is_ok());
}

#[test]
fn a_receipt_that_no_longer_matches_the_chain_refuses_retirement_and_changes_nothing() {
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    settle(&mut coordinator, 200);
    let path = fx.campaign.join(RECEIPT);
    let mut receipt: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    receipt["chain_head_sha256"] = "0".repeat(64).into();
    std::fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let answer = send(&mut coordinator, ResearchRequest::Retire {}, 201);
    assert!(answer.contains("RetirementRefused"), "{answer}");
    assert!(fx.lease_path.join("event-0004.json").exists());
    assert!(
        !fx.lease_path
            .parent()
            .unwrap()
            .read_dir()
            .unwrap()
            .any(|entry| entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".retired-"))
    );
}

#[test]
fn transient_failures_share_one_finite_allowance_that_a_changing_failure_cannot_reset() {
    use crate::autotune::runtime::research_recovery::{HistoricalPending, RecoveredCampaign};
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    let fail = |text: String| -> anyhow::Result<RecoveredCampaign> {
        Err(anyhow::Error::new(HistoricalPending {
            reason: text,
            persistent: false,
        }))
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    for look in 1..8 {
        // A different failure every time still spends the same allowance.
        assert!(coordinator.absorb_historical(&fail(format!("witness {look} is silent"))));
        let (not_before, detail) = coordinator.historical_pending.clone().unwrap();
        assert!(!detail.contains("persistent"), "{detail}");
        assert!(not_before > now && not_before <= now + 6 * 3600 + 5);
    }
    assert!(coordinator.absorb_historical(&fail("yet another witness is silent".into())));
    let (not_before, detail) = coordinator.historical_pending.clone().unwrap();
    assert_eq!(not_before, u64::MAX, "no further periodic look");
    assert!(
        detail.contains("persistent after 8 transient attempts"),
        "{detail}"
    );
    assert!(coordinator.prepare_recovery(now + 365 * 86_400).is_none());
}

#[test]
fn a_typed_contradiction_is_persistent_at_once_and_a_silent_witness_is_not() {
    use crate::autotune::runtime::research_recovery::{HistoricalPending, RecoveredCampaign};
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    let fail = |text: &str, persistent: bool| -> anyhow::Result<RecoveredCampaign> {
        Err(anyhow::Error::new(HistoricalPending {
            reason: text.into(),
            persistent,
        }))
    };
    assert!(coordinator.absorb_historical(&fail("the worker is silent", false)));
    assert!(
        !coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent")
    );
    // The verdict is the settlement's type, not its wording: the same text without it is transient.
    assert!(coordinator.absorb_historical(&fail("neither the adopted one nor sealed", false)));
    assert!(
        !coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent")
    );
    assert!(coordinator.absorb_historical(&fail("the records disagree", true)));
    let (not_before, detail) = coordinator.historical_pending.clone().unwrap();
    assert_eq!(not_before, u64::MAX);
    assert!(detail.contains("persistent"), "{detail}");
}

#[test]
fn after_a_historical_retirement_a_restart_without_its_study_root_or_receipt_admits_nothing() {
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    settle(&mut coordinator, 200);
    let retired = send(&mut coordinator, ResearchRequest::Retire {}, 202);
    assert!(retired.contains("Retired"), "{retired}");
    drop(coordinator);
    let submit = |coordinator: &mut ResearchCoordinator| {
        let (fresh, _) = super::fixture();
        send(
            coordinator,
            ResearchRequest::Submit {
                intent: Box::new(fresh),
            },
            300,
        )
    };
    // The tmpfiles-recreated empty location and an unconfigured study root: the historical record cannot be checked.
    let mut restarted = ResearchCoordinator::new(Some(fx.lease_path.clone()), None, "Ready");
    restarted.set_study_dir(None);
    assert!(submit(&mut restarted).contains("BlockedRetirementUnverified"));
    // The receipt beside the study is gone: the record no longer verifies, and nothing later clears the refusal.
    std::fs::rename(fx.campaign.join(RECEIPT), fx.campaign.join("moved-receipt")).unwrap();
    let mut restarted = ResearchCoordinator::new(Some(fx.lease_path.clone()), None, "Ready");
    restarted.set_study_dir(Some(fx.study.clone()));
    restarted.storage_blocker = None;
    assert!(submit(&mut restarted).contains("BlockedRetirementUnverified"));
    // With the receipt back, the same restart is admitted past the retirement check.
    std::fs::rename(fx.campaign.join("moved-receipt"), fx.campaign.join(RECEIPT)).unwrap();
    let mut restarted = ResearchCoordinator::new(Some(fx.lease_path.clone()), None, "Ready");
    restarted.set_study_dir(Some(fx.study.clone()));
    assert!(!submit(&mut restarted).contains("BlockedRetirementUnverified"));
}

/// Live host only (`--ignored`), read-only: the deployed verifier re-derives the actual historical receipt from the original
/// lease chain, journal and dispatch records (Audit 35 section 1). Paths come from `STUTTER_LIVE_LEASE` and `STUTTER_LIVE_STUDY`.
#[test]
#[ignore = "reads the live host's research campaign and study root"]
fn the_live_historical_receipt_verifies_against_its_original_records() {
    use crate::autotune::research::lease_inspect::historical::verify_receipt;
    let lease = std::env::var("STUTTER_LIVE_LEASE").expect("STUTTER_LIVE_LEASE");
    let study =
        std::path::PathBuf::from(std::env::var("STUTTER_LIVE_STUDY").expect("STUTTER_LIVE_STUDY"));
    let lease =
        File::from(crate::syscall::open_dir_no_symlinks(std::path::Path::new(&lease)).unwrap());
    let verified = verify_receipt(&lease, &study, crate::syscall::geteuid());
    eprintln!("LIVE verify_receipt: {verified:?}");
    verified.expect("the live receipt verifies");
}
