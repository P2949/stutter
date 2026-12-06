use std::os::unix::fs::PermissionsExt;

use super::*;

fn private_dir(parent: &std::path::Path, name: &str) -> (std::path::PathBuf, File) {
    let path = parent.join(name);
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(&path).unwrap();
    (path, file)
}

fn uid() -> u32 {
    crate::syscall::geteuid()
}

#[test]
fn children_are_charged_what_they_recorded_and_an_unrecorded_one_the_whole_active_budget() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    let studies_path = root.path().join("studies");

    // Nothing has run: nothing is spent.
    assert_eq!(spent(&studies, uid(), 1000).unwrap(), Spent::default());

    // Two children recorded their own use; the campaign has spent the sum.
    for (name, active) in [("aaaaaaaaaaaaaaaa", 300), ("bbbbbbbbbbbbbbbb", 450)] {
        let (_, study) = private_dir(&studies_path, name);
        let (_, evidence) = private_dir(&studies_path.join(name), "evidence");
        record(&study, &evidence, uid(), active).unwrap();
    }
    assert_eq!(
        spent(&studies, uid(), 1000).unwrap().active_seconds,
        750,
        "the children's use adds up; it does not reset per child"
    );

    // A live or crashed child without a final budget record has its full active charge and all current evidence bytes.
    let (crashed_path, _) = private_dir(&studies_path, "cccccccccccccccc");
    let (evidence_path, _) = private_dir(&crashed_path, "evidence");
    std::fs::write(evidence_path.join("partial.json"), vec![b'x'; 23]).unwrap();
    let spent = spent(&studies, uid(), 1000).unwrap();
    assert_eq!(spent.active_seconds, 1750);
    let recorded = 23
        + std::fs::metadata(studies_path.join("aaaaaaaaaaaaaaaa/budget.json"))
            .unwrap()
            .len()
        + std::fs::metadata(studies_path.join("bbbbbbbbbbbbbbbb/budget.json"))
            .unwrap()
            .len();
    assert!(
        spent.evidence_bytes >= recorded,
        "{} < {recorded}",
        spent.evidence_bytes
    );
}

#[test]
fn a_recorded_budget_cannot_be_rewritten_to_something_else() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, study) = private_dir(root.path(), "study");
    let (_, evidence) = private_dir(&root.path().join("study"), "evidence");
    record(&study, &evidence, uid(), 100).unwrap();
    // The same record again is fine (a retried write); a different one is refused.
    record(&study, &evidence, uid(), 100).unwrap();
    assert!(record(&study, &evidence, uid(), 5).is_err());
}

#[test]
fn evidence_files_are_refused_before_writing_when_the_campaign_budget_has_no_room() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let study = tmp.path().join("studies").join("0123456789abcdef");
    std::fs::create_dir_all(&study).unwrap();
    for path in [
        tmp.path().to_path_buf(),
        tmp.path().join("studies"),
        study.clone(),
    ] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let open =
        |path: &std::path::Path| File::from(crate::syscall::open_dir_no_symlinks(path).unwrap());
    let (studies, dir) = (open(&tmp.path().join("studies")), open(&study));
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = crate::syscall::geteuid();
    parent.max_evidence_bytes = 1_000;
    let files = vec![("a.json".to_owned(), vec![b'x'; 600])];
    ensure_room(&studies, &dir, &parent, &files).unwrap();
    std::fs::write(study.join("a.json"), &files[0].1).unwrap();
    std::fs::set_permissions(study.join("a.json"), std::fs::Permissions::from_mode(0o600)).unwrap();
    // A retry of the file already written is not charged twice; another 600 bytes do not fit.
    ensure_room(&studies, &dir, &parent, &files).unwrap();
    let more = vec![("b.json".to_owned(), vec![b'y'; 600])];
    let error = ensure_room(&studies, &dir, &parent, &more).unwrap_err();
    assert!(error.is::<crate::autotune::research::report_store::EvidenceBudgetExceeded>());
}

/// The campaign's own files beside its studies are written to the same disk under the same cap.
#[test]
fn the_campaigns_own_files_count_toward_the_evidence_cap() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    assert_eq!(spent(&studies, uid(), 1_000).unwrap().evidence_bytes, 0);
    std::fs::write(
        root.path().join("oracle-truth-campaign.json"),
        vec![b'x'; 700],
    )
    .unwrap();
    let (nested, _) = private_dir(root.path(), "export-partial");
    std::fs::write(nested.join("report.json"), vec![b'y'; 300]).unwrap();
    assert_eq!(spent(&studies, uid(), 1_000).unwrap().evidence_bytes, 1_000);
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    parent.max_evidence_bytes = 999;
    assert_eq!(
        replay(&studies, uid(), &parent, &Default::default()).as_deref(),
        Some("CampaignEvidenceBytesExceeded")
    );
    parent.max_evidence_bytes = 1_000;
    assert_eq!(replay(&studies, uid(), &parent, &Default::default()), None);
}

/// Every try a study ran, the failed and the interrupted ones too, is charged from the times it wrote when it was sealed;
/// a record that charged less, or a try with no times, is not a clean replay.
#[test]
fn a_study_that_charged_less_than_its_tries_ran_is_an_understated_spend() {
    use super::super::{
        AttemptSlot,
        driver::attempt_times::{AttemptTiming, FILE as TIMES},
        journal::{AttemptOutcome, AttemptRecord, ResearchJournal},
    };

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");

    let (study_path, study) = private_dir(&root.path().join("studies"), "0123456789abcdef");
    private_dir(&study_path, "evidence");
    let (_, journal_dir) = private_dir(&study_path, "journal");
    let (dispatch_path, _) = private_dir(&study_path, "dispatch");
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    parent.max_evidence_bytes = 64 * 1024;
    parent.child_study_sha256 = Some("0123456789abcdef".to_owned() + &"a".repeat(48));
    parent.tools.push(super::super::ResearchTool {
        source: super::super::ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    write_new(&study, "intent.json", &serde_json::to_vec(&parent).unwrap()).unwrap();
    let mut journal = ResearchJournal::open(
        journal_dir.into(),
        uid(),
        super::super::driver::build_schedule(&parent).unwrap(),
    )
    .unwrap();
    let first = journal.start().unwrap();
    journal
        .seal_try(AttemptRecord {
            slot: first.clone(),
            outcome: AttemptOutcome::ClassifiedFailure {
                class: super::super::driver_failure::FailureClass::Interrupted,
                code: "EnvironmentInterrupted".into(),
            },
        })
        .unwrap();
    let retry = journal.start().unwrap();
    journal
        .seal(AttemptRecord {
            slot: retry.clone(),
            outcome: AttemptOutcome::Failed {
                code: "FixtureFailure".into(),
            },
        })
        .unwrap();
    drop(journal);
    let times = |slot: AttemptSlot, started_unix, sealed_unix, monotonic_elapsed_ms| {
        let (_, dir) = private_dir(&dispatch_path, &slot.dir_name());
        let timing = AttemptTiming {
            schema: 2,
            slot,
            started_unix,
            sealed_unix,
            monotonic_elapsed_ms,
            sealed_uptime_ms: None,
        };
        write_new(&dir, TIMES, &serde_json::to_vec(&timing).unwrap()).unwrap();
    };
    // An interrupted try of 60 s and a failed retry of 40 s: 61 + 41 charged seconds.
    times(first, 100, 160, 60_000);
    times(retry, 200, 240, 39_000);
    let record = |seconds: u64| {
        let path = study_path.join("budget.json");
        let _ = std::fs::remove_file(&path);
        std::fs::write(
            &path,
            format!(r#"{{"active_seconds":{seconds},"evidence_bytes":0}}"#),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    // Only the first try was charged.
    record(61);
    assert_eq!(
        spent_for_admission(&studies, &parent, 1)
            .unwrap()
            .active_seconds,
        102
    );
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetActiveSecondsUnderstated"))
    );
    record(102);
    assert_eq!(replay(&studies, uid(), &parent, &Default::default()), None);
    let child_intent_path = study_path.join("intent.json");
    let mut rebound: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&child_intent_path).unwrap()).unwrap();
    rebound["child_study_sha256"] = serde_json::json!("f".repeat(64));
    std::fs::write(&child_intent_path, serde_json::to_vec(&rebound).unwrap()).unwrap();
    std::fs::set_permissions(&child_intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(spent_for_admission(&studies, &parent, 1).is_err());
    std::fs::write(&child_intent_path, serde_json::to_vec(&parent).unwrap()).unwrap();
    std::fs::set_permissions(&child_intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::copy(
        dispatch_path.join("0000").join(TIMES),
        dispatch_path.join("0000r1").join(TIMES),
    )
    .unwrap();
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetReplayFailed"))
    );
    std::fs::remove_dir_all(dispatch_path.join("0000r1")).unwrap();
    let conservatively_charged = spent_for_admission(&studies, &parent, 1).unwrap();
    assert!(
        conservatively_charged.active_seconds > u64::from(parent.max_attempt_seconds),
        "a sealed try whose directory vanished is charged the whole frozen attempt window"
    );
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetActiveSecondsUnderstated"))
    );
    std::fs::remove_dir_all(dispatch_path).unwrap();
    assert!(spent_for_admission(&studies, &parent, 1).is_err());
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetReplayFailed"))
    );
}

/// A try with no readable timing costs the whole conservative window whether or not any launch can be shown; a valid timing costs
/// what it measured, and a contradictory one is an integrity refusal.
#[test]
fn a_try_without_a_valid_timing_is_charged_in_full_and_never_zero() {
    use super::super::journal::{AttemptOutcome, AttemptRecord, ResearchJournal};

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    private_dir(root.path(), "studies");
    let (study_path, study) = private_dir(&root.path().join("studies"), "0123456789abcdef");
    let (_, journal_dir) = private_dir(&study_path, "journal");
    let (dispatch_path, _) = private_dir(&study_path, "dispatch");
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    parent.tools.push(super::super::ResearchTool {
        source: super::super::ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    parent.child_study_sha256 = Some("0123456789abcdef".to_owned() + &"a".repeat(48));
    write_new(&study, "intent.json", &serde_json::to_vec(&parent).unwrap()).unwrap();
    let mut journal = ResearchJournal::open(
        journal_dir.into(),
        uid(),
        super::super::driver::build_schedule(&parent).unwrap(),
    )
    .unwrap();
    let slot = journal.start().unwrap();
    journal
        .seal(AttemptRecord {
            slot: slot.clone(),
            outcome: AttemptOutcome::Failed {
                code: "RefusedBeforeLaunch".into(),
            },
        })
        .unwrap();
    drop(journal);
    let maximum = u64::from(parent.max_attempt_seconds) + 1;
    let charged = || {
        attempts_charge(&study, uid(), &parent, "0123456789abcdef")
            .unwrap()
            .seconds
    };
    let (attempt_path, _) = private_dir(&dispatch_path, &slot.dir_name());
    let timing_path = attempt_path.join("attempt-times.json");
    let write_timing = |bytes: &[u8]| {
        let _ = std::fs::remove_file(&timing_path);
        std::fs::write(&timing_path, bytes).unwrap();
        std::fs::set_permissions(&timing_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    assert_eq!(
        charged(),
        maximum,
        "an empty attempt directory without timing is charged in full, never zero"
    );
    write_timing(b"garbage");
    assert_eq!(charged(), maximum, "unreadable timing is charged in full");
    let timing = |slot: &super::super::AttemptSlot, started: u64, sealed: u64| {
        serde_json::to_vec(&serde_json::json!({
            "schema": 2, "slot": slot, "started_unix": started,
            "sealed_unix": sealed, "monotonic_elapsed_ms": 2_000,
            "sealed_uptime_ms": null,
        }))
        .unwrap()
    };
    write_timing(&timing(&slot, 100, 101));
    assert_eq!(charged(), 3, "a timed refusal costs what it measured");
    let mut other = slot.clone();
    other.index += 1;
    write_timing(&timing(&other, 100, 101));
    assert!(
        attempts_charge(&study, uid(), &parent, "0123456789abcdef")
            .err()
            .unwrap()
            .to_string()
            .starts_with("AttemptTimingContradictsItsTry"),
        "a timing that is another try's is an integrity refusal"
    );
    write_timing(&timing(&slot, 200, 100));
    assert!(attempts_charge(&study, uid(), &parent, "0123456789abcdef").is_err());
    std::fs::remove_file(&timing_path).unwrap();
    std::fs::remove_dir_all(&attempt_path).unwrap();
    assert_eq!(
        charged(),
        maximum,
        "a vanished directory is charged in full"
    );
}

/// A reservation is not an expenditure: the frozen fault obligations hold part of the operator's limits back from scientific
/// work, and a campaign that has run nothing has spent nothing, however large the reservation. No fault try is invented,
/// and the reserved share is never added on top of the limits.
#[test]
fn a_reservation_is_held_back_from_the_limits_and_is_never_counted_as_spend() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    let plan = super::super::fault_matrix::ObligationPlanV1::for_intent(&parent).unwrap();
    let (attempts, active, evidence) = scientific_limits(&parent).unwrap();
    // Limits plus reservation never exceed what the operator authorized.
    assert!(
        u64::from(attempts) + u64::from(plan.reserved_attempts) <= u64::from(parent.max_attempts)
    );
    assert!(
        u64::from(active) + plan.reserved_active_seconds + plan.reserved_settlement_seconds
            <= u64::from(parent.max_active_seconds)
    );
    assert!(evidence + plan.reserved_evidence_bytes <= parent.max_evidence_bytes);
    // Nothing ran: nothing was spent, and the reservation alone never trips a limit.
    assert_eq!(
        replay(&studies, uid(), &parent, &std::collections::BTreeMap::new()),
        None
    );
    // The fault obligations' own outcome record, in the campaign directory, is the only trace of a slot that was not run:
    // it carries no tries or seconds, so it cannot be double counted as a child's spend.
    assert_eq!(
        spent(&studies, uid(), u64::from(parent.max_active_seconds)).unwrap(),
        Spent::default()
    );
}
