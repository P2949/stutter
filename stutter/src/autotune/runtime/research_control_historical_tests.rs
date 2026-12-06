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

    let retired: serde_json::Value =
        serde_json::from_str(&send(&mut coordinator, ResearchRequest::Retire {}, 202)).unwrap();
    assert_eq!(retired["code"], "Retired", "{retired}");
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
    coordinator.historical_streak = None;
    coordinator.set_historical_factory(Some(Arc::new(|_| Ok(Now::quiet().witnesses()))));
    settle(&mut coordinator, 300);
    assert!(fx.campaign.join(RECEIPT).exists());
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
fn an_identical_failure_backs_off_finitely_and_is_reported_persistent_and_a_changed_one_starts_over()
 {
    use crate::autotune::runtime::research_recovery::{HistoricalPending, RecoveredCampaign};
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    let fail = |text: &str| -> anyhow::Result<RecoveredCampaign> {
        Err(anyhow::Error::new(HistoricalPending(text.into())))
    };
    let mut pauses = Vec::new();
    for _ in 0..8 {
        assert!(coordinator.absorb_historical(&fail("the worker is silent")));
        let (not_before, _) = coordinator.historical_pending.clone().unwrap();
        pauses.push(not_before);
    }
    assert!(
        coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent after 8")
    );
    // The pause never exceeds the ceiling.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    assert!(pauses.iter().all(|until| *until <= now + 6 * 3600 + 5));
    assert!(coordinator.absorb_historical(&fail("another witness is missing")));
    assert!(
        !coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent")
    );
}

#[test]
fn a_contradiction_in_the_records_is_persistent_at_once_and_a_silent_witness_is_not() {
    use crate::autotune::runtime::research_recovery::{HistoricalPending, RecoveredCampaign};
    let fx = historical();
    let mut coordinator = coordinator(&fx, Now::quiet());
    let fail = |text: &str| -> anyhow::Result<RecoveredCampaign> {
        Err(anyhow::Error::new(HistoricalPending(text.into())))
    };
    assert!(coordinator.absorb_historical(&fail("the worker is silent")));
    assert!(
        !coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent")
    );
    assert!(coordinator.absorb_historical(&fail(
        "UnsafeToResume: try 0009 is neither the adopted one nor sealed"
    )));
    assert!(
        coordinator
            .historical_detail()
            .unwrap()
            .contains("persistent")
    );
}
