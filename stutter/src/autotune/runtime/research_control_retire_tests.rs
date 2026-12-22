use std::os::unix::fs::PermissionsExt;

use super::{fixture, send, *};

/// The controller's campaign directory inside a private parent, as the service's state directory holds it.
fn campaign_dir() -> (tempfile::TempDir, std::path::PathBuf) {
    let parent = tempfile::tempdir().unwrap();
    std::fs::set_permissions(parent.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = parent.path().join("research-campaign");
    std::fs::create_dir(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    (parent, dir)
}

#[test]
fn a_settled_partial_campaign_retires_once_and_a_distinct_intent_is_then_admitted() {
    let (parent, dir) = campaign_dir();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(Some(dir.clone()), Some(facts.clone()), "Ready");
    coordinator.set_retire_token_witness(Some(Box::new(|| Ok(0))));
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 100).contains("NoCampaign"));
    let submit = |intent: &crate::autotune::research::ResearchIntentV1| ResearchRequest::Submit {
        intent: Box::new(intent.clone()),
    };
    assert!(send(&mut coordinator, submit(&intent), 100).contains("await_safe_window"));
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 101).contains("CampaignActive"));
    assert!(send(&mut coordinator, ResearchRequest::Cancel {}, 102).contains("\"aborted\""));

    let retired: serde_json::Value =
        serde_json::from_str(&send(&mut coordinator, ResearchRequest::Retire {}, 103)).unwrap();
    assert_eq!(retired["code"], "Retired");
    let kept = parent.path().join(retired["kept_as"].as_str().unwrap());
    assert!(
        kept.join("event-0001.json").exists(),
        "the original history is kept"
    );
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let status = send(&mut coordinator, ResearchRequest::Status {}, 104);
    assert!(status.contains("\"idle\""), "{status}");

    // The same intent is never re-admitted; a distinct one needs its own submission.
    assert!(send(&mut coordinator, submit(&intent), 105).contains("IntentAlreadyRetired"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let mut other = intent.clone();
    other.max_attempts -= 1;
    // Audit 36 section 6.2: the facts collected before the retired campaign are gone; only a fresh inventory makes the
    // controller ready again.
    let pending = send(&mut coordinator, submit(&other), 106);
    assert!(pending.contains("BlockedHostRefreshPending"), "{pending}");
    let status = send(&mut coordinator, ResearchRequest::Status {}, 106);
    assert!(
        status.contains("\"code\":\"BlockedHostRefreshPending\""),
        "{status}"
    );
    coordinator.set_host_context(Ok(facts.clone()));
    assert!(send(&mut coordinator, submit(&other), 106).contains("await_safe_window"));
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 107).contains("CampaignActive"));
    drop(coordinator);

    // A restart after retirement finds nothing to recover, and the retired campaign is still on disk.
    let (parent2, dir2) = campaign_dir();
    let mut restarted = ResearchCoordinator::new(Some(dir2), Some(facts), "Ready");
    assert!(send(&mut restarted, ResearchRequest::Status {}, 108).contains("\"idle\""));
    assert!(kept.exists());
    drop((parent, parent2));
}

#[test]
fn retirement_is_refused_while_the_controller_still_owes_the_campaign_anything() {
    let (_parent, dir) = campaign_dir();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(Some(dir.clone()), Some(facts), "Ready");
    coordinator.set_retire_token_witness(Some(Box::new(|| Ok(0))));
    let submit = ResearchRequest::Submit {
        intent: Box::new(intent),
    };
    send(&mut coordinator, submit, 100);
    send(&mut coordinator, ResearchRequest::Cancel {}, 101);
    for (blocked, code) in [
        ("recheck", "FinalizationPending"),
        ("action", "CampaignHoldsResources"),
    ] {
        match blocked {
            "recheck" => coordinator.terminal_recheck_pending = true,
            _ => coordinator.mutable_action_present = true,
        }
        assert!(send(&mut coordinator, ResearchRequest::Retire {}, 102).contains(code));
        coordinator.terminal_recheck_pending = false;
        coordinator.mutable_action_present = false;
        assert!(
            dir.join("event-0001.json").exists(),
            "a refusal changes nothing"
        );
    }
    coordinator.storage_blocker = Some("UnsafeToResume");
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 103).contains("UnsafeToResume"));
    coordinator.storage_blocker = None;
    assert!(send(&mut coordinator, ResearchRequest::Retire {}, 104).contains("Retired"));
}

#[test]
fn facts_answers_with_the_residents_own_values_or_names_why_it_has_none() {
    let (_parent, dir) = campaign_dir();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(Some(dir.clone()), Some(facts), "Ready");
    let answer: serde_json::Value =
        serde_json::from_str(&send(&mut coordinator, ResearchRequest::Facts {}, 100)).unwrap();
    assert_eq!(answer["status"], "ok");
    // The values an intent has to carry are exactly the ones admission compares.
    assert_eq!(
        answer["facts"]["source_sha256"],
        intent.source_sha256.as_str()
    );
    assert_eq!(
        answer["facts"]["policy_sha256"],
        intent.policy_sha256.as_str()
    );
    assert_eq!(answer["facts"]["boot_id"], intent.boot_id.as_str());
    assert_eq!(answer["facts"]["build_id"], intent.build_id);

    let mut blind = ResearchCoordinator::new(Some(dir), None, "BlockedSteamLogin");
    let refused = send(&mut blind, ResearchRequest::Facts {}, 100);
    assert!(
        refused.contains("blocked") && refused.contains("BlockedSteamLogin"),
        "{refused}"
    );
}

#[test]
fn the_facts_answer_is_small_read_only_and_carries_no_path_or_account() {
    let (_parent, dir) = campaign_dir();
    let (_, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(Some(dir), Some(facts), "Ready");
    let before = coordinator.status();
    let answer = send(&mut coordinator, ResearchRequest::Facts {}, 100);
    assert!(answer.len() <= 4096, "{} bytes", answer.len());
    assert!(
        !answer.contains("/home/") && !answer.contains("/nix/"),
        "{answer}"
    );
    assert!(!answer.to_ascii_lowercase().contains("steamid"), "{answer}");
    assert_eq!(
        coordinator.status(),
        before,
        "asking for facts changes nothing"
    );
}

#[test]
fn a_facts_request_cannot_carry_facts_of_its_own() {
    assert!(serde_json::from_str::<ResearchRequest>(r#"{"verb":"facts"}"#).is_ok());
    for body in [
        r#"{"verb":"facts","source_sha256":"00"}"#,
        r#"{"verb":"facts","facts":{"build_id":1}}"#,
        r#"{"verb":"facts","policy_sha256":"00","boot_id":"x"}"#,
    ] {
        assert!(
            serde_json::from_str::<ResearchRequest>(body).is_err(),
            "{body} was accepted"
        );
    }
}
