//! The reboot handoff as admission reads it (PLAN P-05, A50-05, A51-04).
use super::*;

/// The layout the resident runs with: the lease in one directory, the study below the studies directory.
#[test]
fn a_reboot_handoff_spans_the_lease_and_the_study_and_admission_reads_it() {
    use std::{fs::File, os::unix::fs::MetadataExt};

    use crate::autotune::research::{
        AttemptOutcome, AttemptRecord, ResearchIntentV1, ResearchJournal, StudyRootIdentity,
        driver::build_schedule,
        reboot_resume::{
            Gate, Observed, PredecessorV1, admission, checkpoint_observing, verify_observing,
        },
        report_store::{build_from_dirs, write_new, write_report},
    };

    let private = |path: &std::path::Path| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let (lease_root, studies_root) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    private(lease_root.path());
    private(studies_root.path());
    let uid = crate::syscall::geteuid();
    let (mut intent, mut facts) = fixture();
    let meta = std::fs::metadata(studies_root.path()).unwrap();
    let root = StudyRootIdentity {
        device: meta.dev(),
        inode: meta.ino(),
    };
    (intent.uid, facts.uid) = (uid, uid);
    (intent.study_root, facts.study_root) = (Some(root), Some(root));
    // A schedule compares two tools.
    let mut control = intent.tools[0].clone();
    control.source = crate::autotune::research::ProtonSource::ValveStable;
    control.identity_sha256 = "9".repeat(64);
    intent.tools.push(control.clone());
    facts.tools.push(control);
    let digest = intent.digest().unwrap();

    // One sealed, failed attempt with the report its journal gives.
    let study_path = studies_root.path().join(&digest[..16]);
    for path in [
        &study_path,
        &study_path.join("journal"),
        &study_path.join("evidence"),
    ] {
        std::fs::create_dir(path).unwrap();
        private(path);
    }
    let study = File::open(&study_path).unwrap();
    write_new(&study, "intent.json", &serde_json::to_vec(&intent).unwrap()).unwrap();
    let mut journal = ResearchJournal::open(
        crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap(),
        uid,
        build_schedule(&intent).unwrap(),
    )
    .unwrap();
    let slot = journal.start().unwrap();
    let outcome = AttemptOutcome::Failed {
        code: "ExitedWithoutNativeResult".into(),
    };
    journal.seal(AttemptRecord { slot, outcome }).unwrap();
    let evidence = File::open(study_path.join("evidence")).unwrap();
    write_report(
        &study,
        &build_from_dirs(&intent, &journal, &evidence).unwrap(),
    )
    .unwrap();
    drop(journal);

    let boot = |id: &str| {
        Ok(Observed {
            boot_id: id.to_owned(),
            binary_sha256: "b".repeat(64),
            system_generation: "/nix/store/system".into(),
            game_running: false,
            worker_tokens: 0,
        })
    };
    let lease_dir = File::open(lease_root.path()).unwrap();
    let opened = || crate::syscall::open_dir_no_symlinks(lease_root.path()).unwrap();
    let live =
        CampaignLease::create(opened(), intent.clone(), facts.clone(), 100, 123, 456).unwrap();
    let refused = checkpoint_observing(&study, &lease_dir, uid, &|| panic!("not read"), "", 101)
        .expect_err("a held lease records nothing");
    assert!(format!("{refused:#}").contains("in use"), "{refused:#}");
    drop(live);
    let refused = checkpoint_observing(&study, &lease_dir, uid, &|| panic!("not read"), "", 101)
        .expect_err("an unretired lease records nothing");
    assert!(refused.to_string().contains("still open"), "{refused}");
    // The campaign is retired: the lease directory is empty again.
    for entry in std::fs::read_dir(lease_root.path()).unwrap() {
        std::fs::remove_file(entry.unwrap().path()).unwrap();
    }
    // The lease directory itself is not a study.
    assert!(checkpoint_observing(&lease_dir, &lease_dir, uid, &|| boot("a"), "", 102).is_err());

    let record = checkpoint_observing(&study, &lease_dir, uid, &|| boot("a"), "", 103).unwrap();
    assert_eq!(
        (record.consumed.studies, record.consumed.attempts_failed),
        (1, 1)
    );
    assert_eq!(std::fs::read_dir(lease_root.path()).unwrap().count(), 0);

    let studies = File::open(studies_root.path()).unwrap();
    let other = "0".repeat(64);
    let submit = |intent: &ResearchIntentV1| {
        let mut coordinator = ResearchCoordinator::new(
            Some(lease_root.path().to_path_buf()),
            Some(facts.clone()),
            "Ready",
        );
        coordinator.set_study_dir(Some(studies_root.path().to_path_buf()));
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent.clone()),
            },
            104,
        )
    };
    assert_eq!(admission(&studies, uid, &intent, &other), Gate::Unverified);
    let refused = submit(&intent);
    assert!(
        refused.contains("BlockedRebootTransitionUnverified"),
        "{refused}"
    );
    assert_eq!(std::fs::read_dir(lease_root.path()).unwrap().count(), 0);

    let verified = verify_observing(&study, &lease_dir, uid, &|| boot("b"), false).unwrap();
    assert_eq!(verified.consumed, record.consumed);
    assert_eq!(admission(&studies, uid, &intent, &other), Gate::Clear);
    assert_eq!(admission(&studies, uid, &intent, &digest), Gate::Recorded);
    let replay = submit(&intent);
    assert!(replay.contains("IntentSealedBeforeReboot"), "{replay}");

    continuations(studies_root.path(), &studies, &intent, &record);
    let mut unknown = intent.clone();
    unknown.predecessor = Some(PredecessorV1 {
        intent_sha256: other.clone(),
        record_sha256: other.clone(),
    });
    let refused = submit(&unknown);
    assert!(refused.contains("PredecessorRefused"), "{refused}");
    assert_eq!(std::fs::read_dir(lease_root.path()).unwrap().count(), 0);

    // An arrival that is missing, or names another record or the boot that wrote it, leaves the handoff unverified.
    let arrived = study_path.join("reboot/resume-0001.arrived.json");
    let good = std::fs::read_to_string(&arrived).unwrap();
    let digest_of_record = good.split('"').find(|part| part.len() == 64).unwrap();
    for broken in [
        good.replace(digest_of_record, &other),
        good.replace("\"b\"", "\"a\""),
        "{".to_owned(),
    ] {
        std::fs::write(&arrived, broken).unwrap();
        assert_eq!(admission(&studies, uid, &intent, &other), Gate::Unverified);
    }
    // Neither an empty boot nor another schema is an arrival.
    for forged in [
        good.replace("\"b\"", "\"\""),
        good.replace("\"schema\":2", "\"schema\":9"),
    ] {
        std::fs::write(&arrived, forged).unwrap();
        assert_eq!(admission(&studies, uid, &intent, &other), Gate::Unverified);
    }
    std::fs::write(&arrived, &good).unwrap();
    assert_eq!(admission(&studies, uid, &intent, &other), Gate::Clear);
    std::fs::remove_file(&arrived).unwrap();
    assert_eq!(admission(&studies, uid, &intent, &other), Gate::Unverified);
    // A study moved to another name no longer carries its campaign's record.
    let moved = studies_root.path().join("0123456789abcdef");
    std::fs::rename(&study_path, &moved).unwrap();
    assert_eq!(admission(&studies, uid, &intent, &other), Gate::Unverified);
}

/// A51-04: the gate is judged while the lease is held, so no handoff can be recorded between judging and creating.
#[test]
fn the_reboot_gate_is_judged_under_the_lease_lock() {
    use std::fs::File;

    use crate::autotune::research::reboot_resume::checkpoint_observing;

    let private = |path: &std::path::Path| {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let (lease_root, study) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    private(lease_root.path());
    private(study.path());
    let (mut intent, mut facts) = fixture();
    let uid = crate::syscall::geteuid();
    (intent.uid, facts.uid) = (uid, uid);
    let open = |path: &std::path::Path| crate::syscall::open_dir_no_symlinks(path).unwrap();
    let mut judged = false;
    let admit = || {
        judged = true;
        let lease = File::open(lease_root.path()).unwrap();
        let refused = checkpoint_observing(
            &File::open(study.path()).unwrap(),
            &lease,
            uid,
            &|| panic!("not read"),
            "",
            101,
        )
        .expect_err("a handoff cannot be recorded while admission is being judged");
        assert!(format!("{refused:#}").contains("in use"), "{refused:#}");
        anyhow::bail!("refused")
    };
    let lease = open(lease_root.path());
    assert!(CampaignLease::create_guarded(lease, intent, facts, 100, (123, 456), admit).is_err());
    assert!(judged);
    assert_eq!(std::fs::read_dir(lease_root.path()).unwrap().count(), 0);
}

/// P-05: after the verified reboot one freshly issued intent may continue the recorded campaign, within what is left.
fn continuations(
    root: &std::path::Path,
    studies: &std::fs::File,
    before: &crate::autotune::research::ResearchIntentV1,
    record: &crate::autotune::research::reboot_resume::Checkpoint,
) {
    use crate::autotune::research::{
        ResearchIntentV1,
        reboot_resume::{Gate, PredecessorV1, admission},
        report_store::write_new,
    };

    let uid = crate::syscall::geteuid();
    let before_digest = before.digest().unwrap();
    let record_path = root
        .join(&before_digest[..16])
        .join("reboot/resume-0001.json");
    let record_sha256 = stutter_core::hash::sha256_hex(&std::fs::read(record_path).unwrap());
    let longest = before
        .max_attempt_seconds
        .max(before.long_attempt_seconds.unwrap_or(0));
    let mut next = before.clone();
    next.boot_id = "b".into();
    next.session_id = "12".into();
    next.issued_unix_seconds = record.written_unix + 1;
    next.max_attempts -= 1;
    next.max_active_seconds -= longest;
    next.max_evidence_bytes = before.max_evidence_bytes / 2;
    next.predecessor = Some(PredecessorV1 {
        intent_sha256: before_digest,
        record_sha256,
    });
    let gate = |intent: &ResearchIntentV1| {
        admission(studies, uid, intent, &intent.digest().unwrap_or_default())
    };
    assert_eq!(gate(&next), Gate::Clear);

    let changes: [fn(&mut ResearchIntentV1); 10] = [
        |i| i.max_attempts += 1,
        |i| i.max_active_seconds += 1,
        |i| i.max_evidence_bytes = u64::MAX,
        |i| i.deadline_unix_seconds += 1,
        |i| i.max_attempt_seconds += 1,
        |i| i.policy_sha256 = "0".repeat(64),
        |i| i.boot_id = "c".into(),
        |i| i.issued_unix_seconds = 0,
        |i| i.predecessor.as_mut().unwrap().record_sha256 = "0".repeat(64),
        |i| i.predecessor.as_mut().unwrap().intent_sha256 = "0".repeat(64),
    ];
    for (case, change) in changes.iter().enumerate() {
        let mut refused = next.clone();
        change(&mut refused);
        assert_eq!(
            admission(studies, uid, &refused, "0000"),
            Gate::Predecessor,
            "change {case}"
        );
    }

    // The same intent asking again is not its own rival; a second successor of one record is.
    let digest = next.digest().unwrap();
    let claim = root.join(&digest[..16]);
    std::fs::create_dir(&claim).unwrap();
    std::fs::set_permissions(&claim, std::fs::Permissions::from_mode(0o700)).unwrap();
    write_new(
        &std::fs::File::open(&claim).unwrap(),
        "intent.json",
        &serde_json::to_vec(&next).unwrap(),
    )
    .unwrap();
    assert_eq!(gate(&next), Gate::Clear);
    let mut second = next.clone();
    second.session_id = "13".into();
    assert_eq!(gate(&second), Gate::Predecessor);
    std::fs::remove_dir_all(claim).unwrap();
}
