//! The whole try population, the worker obligation and the version-3 receipt of a historical settlement (Audit 32 section 2).
use super::*;
use crate::autotune::research::worker_provenance::WorkerHistoryBasis;

fn with_earlier() -> Fixture {
    fixture_with(OLD_BOOT, OLD_BOOT, true)
}

fn names(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    out.sort();
    out
}

#[test]
fn an_earlier_sealed_try_is_proved_on_its_own_records_and_bound_into_the_receipt() {
    let fx = with_earlier();
    let before = tree(&fx.study);
    let receipt = settle_with(&fx, Now::quiet()).unwrap();
    assert_eq!(receipt.schema_version, 3);
    assert_eq!(receipt.attempt_dir, "0001");
    assert_eq!(receipt.tries.len(), 1);
    let earlier = &receipt.tries[0];
    assert_eq!(earlier.dir, "0000");
    assert!(earlier.launch_sent && earlier.claims.iter().all(|c| c.claim_marker.is_some()));
    assert_eq!(
        earlier.population.len(),
        names(&fx.campaign.join("dispatch/0000")).len()
    );
    assert_eq!(
        receipt
            .journal_population
            .iter()
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>(),
        names(&fx.campaign.join("journal"))
    );
    assert_eq!(receipt.worker.basis, WorkerHistoryBasis::CompleteHistory);
    // Nothing original changed: the only new file is the receipt.
    let after = tree(&fx.study);
    assert_eq!(after.len(), before.len() + 1);
    assert!(before.iter().all(|entry| after.contains(entry)));
    assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_ok());
}

#[test]
fn a_started_try_with_no_records_is_a_contradiction_not_a_prelaunch_proof() {
    let fx = with_earlier();
    std::fs::remove_dir_all(fx.campaign.join("dispatch/0000")).unwrap();
    let error = settle_with(&fx, Now::quiet()).unwrap_err();
    assert!(is_contradiction(&error), "{error:#}");
    assert!(
        format!("{error:#}").contains("no dispatch records"),
        "{error:#}"
    );
    assert!(!fx.campaign.join(RECEIPT).exists());
    // A stray try is a contradiction too, and a silent witness is not.
    let fx = historical();
    std::fs::create_dir(fx.campaign.join("dispatch/0009")).unwrap();
    private(&fx.campaign.join("dispatch/0009"));
    assert!(is_contradiction(
        &settle_with(&fx, Now::quiet()).unwrap_err()
    ));
    let fx = historical();
    let mut silent = Now::quiet();
    silent.tokens = None;
    assert!(!is_contradiction(&settle_with(&fx, silent).unwrap_err()));
}

#[test]
fn an_earlier_try_whose_launch_may_still_run_or_whose_claim_is_forged_is_not_settled() {
    // The earlier try's unit is still active now: unknown, not a contradiction.
    let fx = with_earlier();
    let mut active = Now::quiet();
    active.unit = Some(UnitState::Active);
    let error = settle_with(&fx, active).unwrap_err();
    assert!(
        format!("{error:#}").contains("earlier try 0000"),
        "{error:#}"
    );
    assert!(!is_contradiction(&error));
    // An earlier claim that is not its own ticket's digest is the records contradicting themselves.
    let fx = with_earlier();
    let dir = fx.campaign.join("dispatch/0000");
    let used = names(&dir)
        .into_iter()
        .find(|n| n.starts_with("used-"))
        .unwrap();
    std::fs::remove_file(dir.join(&used)).unwrap();
    write_private(&dir.join(&used), b"claimed-by-someone-else");
    let error = settle_with(&fx, Now::quiet()).unwrap_err();
    assert!(is_contradiction(&error), "{error:#}");
    assert!(!fx.campaign.join(RECEIPT).exists());
}

#[test]
fn the_worker_obligation_is_unknown_without_a_history_and_contradicted_by_an_unsettled_one() {
    let fx = historical();
    let mut missing = Now::quiet();
    missing.worker = Err(None);
    let error = settle_with(&fx, missing).unwrap_err();
    assert!(
        format!("{error:#}").contains("WorkerHistoryUnavailable"),
        "{error:#}"
    );
    assert!(!is_contradiction(&error));
    let mut unsettled = Now::quiet();
    unsettled.worker = Err(Some("WorkerTransactionNotRestored"));
    let error = settle_with(&fx, unsettled).unwrap_err();
    assert!(is_contradiction(&error), "{error:#}");
    assert!(!fx.campaign.join(RECEIPT).exists());
}

#[test]
fn a_version_3_receipt_rederives_the_journal_and_dispatch_population_and_a_version_2_one_is_never_proof()
 {
    type Edit = Box<dyn Fn(&Fixture)>;
    let edits: Vec<(&str, Edit)> = vec![
        (
            "a journal record changed",
            Box::new(|fx| {
                let started = fx.campaign.join("journal/0001.started");
                let mut bytes = std::fs::read(&started).unwrap();
                bytes.push(b' ');
                write_private(&started, &bytes);
            }),
        ),
        (
            "an earlier try's record changed",
            Box::new(|fx| {
                write_private(&fx.campaign.join("dispatch/0000/stray"), b"x");
            }),
        ),
        (
            "a try directory appeared",
            Box::new(|fx| {
                std::fs::create_dir(fx.campaign.join("dispatch/0002")).unwrap();
                private(&fx.campaign.join("dispatch/0002"));
            }),
        ),
        (
            "evidence appeared",
            Box::new(|fx| write_private(&fx.campaign.join("evidence/late.json"), b"{}")),
        ),
    ];
    for (what, edit) in edits {
        let fx = with_earlier();
        settle_with(&fx, Now::quiet()).unwrap();
        assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_ok());
        edit(&fx);
        assert!(
            verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_err(),
            "{what} must stop the receipt verifying"
        );
    }
    // A receipt naming another adopted try is refused: the journal names the adopted try, not the receipt.
    let fx = with_earlier();
    settle_with(&fx, Now::quiet()).unwrap();
    let path = fx.campaign.join(RECEIPT);
    let mut value: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    value["attempt_dir"] = "0000".into();
    write_private(&path, &serde_json::to_vec(&value).unwrap());
    assert!(verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).is_err());
    // A version-2 receipt is kept as written and never read as proof.
    let fx = historical();
    write_private(
        &fx.campaign.join("historical-settlement-v2.json"),
        b"{\"schema_version\":2}",
    );
    let error = verify_receipt(&open(&fx.lease_path), &fx.study, fx.uid).unwrap_err();
    assert!(
        format!("{error:#}").contains("no historical settlement receipt"),
        "{error:#}"
    );
    let receipt = settle_with(&fx, Now::quiet()).unwrap();
    assert_eq!(receipt.schema_version, 3);
    assert_eq!(
        std::fs::read(fx.campaign.join("historical-settlement-v2.json")).unwrap(),
        b"{\"schema_version\":2}"
    );
}
