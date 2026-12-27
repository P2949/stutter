use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
};

use super::*;

#[test]
fn compatibility_is_derived_from_the_recorded_class_and_unresolved_cannot_be_sealed() {
    use super::super::driver_failure::FailureClass;
    let failure = |class, code: &str| AttemptOutcome::ClassifiedFailure {
        class,
        code: code.into(),
    };
    assert_eq!(
        failure(FailureClass::Incompatible, "OtherDiagnostic").compatibility_failure(),
        Some("ExitedWithoutNativeResult")
    );
    assert_eq!(
        failure(FailureClass::Integrity, "ExitedWithoutNativeResult").compatibility_failure(),
        Some("UnqualifiedFailure")
    );
    assert_eq!(
        AttemptOutcome::Failed {
            code: "ExitedWithoutNativeResult".into()
        }
        .compatibility_failure(),
        Some("UnqualifiedFailure")
    );
    assert!(validate_outcome(&failure(FailureClass::OwnershipUnresolved, "Unsettled")).is_err());
}

fn schedule() -> Vec<AttemptSlot> {
    [ProtonSource::Ge, ProtonSource::Em]
        .into_iter()
        .enumerate()
        .map(|(index, arm)| AttemptSlot {
            study_sha256: "a".repeat(64),
            context_sha256: "b".repeat(64),
            index: index as u32,
            attempt: 0,
            arm,
        })
        .collect()
}

fn open(path: &std::path::Path) -> anyhow::Result<ResearchJournal> {
    ResearchJournal::open(
        crate::syscall::open_dir_nofollow(path)?,
        crate::syscall::geteuid(),
        schedule(),
    )
}

fn private_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

fn record(slot: AttemptSlot) -> AttemptRecord {
    AttemptRecord {
        slot,
        outcome: AttemptOutcome::Completed {
            evidence_sha256: "c".repeat(64),
        },
    }
}

#[test]
fn terminal_classified_failures_forbid_start_and_forged_later_records() {
    use super::super::driver_failure::FailureClass;
    for class in [
        FailureClass::Environment,
        FailureClass::Resource,
        FailureClass::Integrity,
        FailureClass::Health,
    ] {
        let dir = private_dir();
        let mut journal = open(dir.path()).unwrap();
        let slot = journal.start().unwrap();
        journal
            .seal(AttemptRecord {
                slot,
                outcome: AttemptOutcome::ClassifiedFailure {
                    class,
                    code: "Stopped".into(),
                },
            })
            .unwrap();
        assert!(journal.start().is_err());
        drop(journal);
        let reopened = open(dir.path()).unwrap();
        assert_eq!(
            reopened
                .verify()
                .unwrap()
                .last()
                .unwrap()
                .outcome
                .terminal_failure(),
            Some(class)
        );
    }
    // A self-consistent pair of seals is still illegal if the first is changed to terminal.
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    journal.seal(record(first)).unwrap();
    let second = journal.start().unwrap();
    journal.seal(record(second)).unwrap();
    let path = dir.path().join("0000.json");
    let mut seal: Seal = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    seal.record.outcome = AttemptOutcome::ClassifiedFailure {
        class: FailureClass::Integrity,
        code: "Stopped".into(),
    };
    seal.record_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&seal.record).unwrap());
    fs::write(path, serde_json::to_vec(&seal).unwrap()).unwrap();
    assert!(journal.verify().is_err());
    drop(journal);
    assert!(open(dir.path()).is_err());
}

#[test]
fn sealed_prefix_resumes_and_exclusive_lock_rejects_a_duplicated_descriptor() {
    let dir = private_dir();
    let fd = crate::syscall::open_dir_nofollow(dir.path()).unwrap();
    let duplicate = fd.try_clone().unwrap();
    let mut journal = ResearchJournal::open(fd, crate::syscall::geteuid(), schedule()).unwrap();
    assert!(ResearchJournal::open(duplicate, crate::syscall::geteuid(), schedule()).is_err());
    let first = journal.start().unwrap();
    assert!(journal.start().is_err());
    journal.seal(record(first.clone())).unwrap();
    assert_eq!(journal.verify().unwrap(), vec![record(first)]);
    drop(journal);
    let mut resumed = open(dir.path()).unwrap();
    let second = resumed.start().unwrap();
    assert_eq!(second.index, 1);
    resumed.seal(record(second)).unwrap();
    assert_eq!(resumed.verify().unwrap().len(), 2);
    assert!(resumed.start().is_err());
}

#[test]
fn interrupted_attempt_and_temporary_files_are_never_replayed() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    journal.start().unwrap();
    drop(journal);
    assert!(matches!(open(dir.path()), Err(error) if error.to_string().contains("UnsafeToResume")));
    let other = private_dir();
    fs::write(other.path().join("0000.tmp"), b"torn").unwrap();
    assert!(open(other.path()).is_err());
}

#[test]
fn wrong_slot_and_bad_result_cannot_create_a_seal() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    let mut wrong_slot = record(first.clone());
    wrong_slot.slot.index = 1;
    assert!(journal.seal(wrong_slot).is_err());
    let mut bad_digest = record(first.clone());
    bad_digest.outcome = AttemptOutcome::Completed {
        evidence_sha256: "0".into(),
    };
    assert!(journal.seal(bad_digest).is_err());
    assert!(!dir.path().join("0000.json").exists());
    assert!(!dir.path().join("0000.tmp").exists());
    journal.seal(record(first)).unwrap();
    fs::copy(
        dir.path().join("0000.started"),
        dir.path().join("0002.started"),
    )
    .unwrap();
    assert!(journal.verify().is_err());
}

#[test]
fn altered_seals_wrong_context_and_symlinks_fail_closed() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let slot = journal.start().unwrap();
    journal.seal(record(slot)).unwrap();
    drop(journal);
    fs::write(dir.path().join("0000.json"), b"{}").unwrap();
    assert!(open(dir.path()).is_err());

    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let slot = journal.start().unwrap();
    journal.seal(record(slot)).unwrap();
    drop(journal);
    let mut wrong = schedule();
    for slot in &mut wrong {
        slot.context_sha256 = "d".repeat(64);
    }
    assert!(
        ResearchJournal::open(
            crate::syscall::open_dir_nofollow(dir.path()).unwrap(),
            crate::syscall::geteuid(),
            wrong
        )
        .is_err()
    );
    let mut changed_future_arm = schedule();
    changed_future_arm[1].arm = ProtonSource::ValveExperimental;
    assert!(
        ResearchJournal::open(
            crate::syscall::open_dir_nofollow(dir.path()).unwrap(),
            crate::syscall::geteuid(),
            changed_future_arm,
        )
        .is_err()
    );

    let dir = private_dir();
    symlink("/etc/passwd", dir.path().join("0000.started")).unwrap();
    assert!(open(dir.path()).is_err());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(open(dir.path()).is_err());
}

fn recovery_open(path: &std::path::Path) -> anyhow::Result<(ResearchJournal, Option<AttemptSlot>)> {
    ResearchJournal::open_for_recovery(
        crate::syscall::open_dir_nofollow(path)?,
        crate::syscall::geteuid(),
        schedule(),
    )
}

#[test]
fn a_restarted_journal_adopts_one_unsealed_attempt_and_seals_it_without_replay() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    // The controller crashes after the durable start marker: dropping releases the lock.
    drop(journal);
    // A normal open still refuses the interrupted attempt.
    assert!(open(dir.path()).is_err());
    let (mut journal, adopted) = recovery_open(dir.path()).unwrap();
    assert_eq!(adopted, Some(first.clone()));
    journal
        .seal(AttemptRecord {
            slot: first,
            outcome: AttemptOutcome::Failed {
                code: "InterruptedBeforeDispatch".into(),
            },
        })
        .unwrap();
    drop(journal);
    // After the seal the journal opens normally and the next start is the NEXT slot.
    let mut journal = open(dir.path()).unwrap();
    assert_eq!(journal.start().unwrap().index, 1);
}

#[test]
fn recovery_removes_only_the_expected_uncommitted_attempt_seal_temp() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    drop(journal);
    fs::write(dir.path().join("0000.tmp"), b"partial seal").unwrap();
    fs::set_permissions(
        dir.path().join("0000.tmp"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    let (_journal, adopted) = recovery_open(dir.path()).unwrap();
    assert_eq!(adopted, Some(first));
    assert!(!dir.path().join("0000.tmp").exists());
}

#[test]
fn a_sealed_prefix_has_nothing_to_adopt_and_a_torn_journal_is_refused() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    journal.seal(record(first)).unwrap();
    drop(journal);
    let (_journal, adopted) = recovery_open(dir.path()).unwrap();
    assert_eq!(adopted, None);
    drop(_journal);

    // Two started-but-unsealed attempts can never come from the real driver.
    let torn = private_dir();
    for name in ["0000.started", "0001.started"] {
        let path = torn.path().join(name);
        fs::write(&path, b"{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    assert!(recovery_open(torn.path()).is_err());
}

fn interruption(slot: AttemptSlot) -> AttemptRecord {
    AttemptRecord {
        slot,
        outcome: AttemptOutcome::ClassifiedFailure {
            class: super::super::driver_failure::FailureClass::Interrupted,
            code: "Interrupted".into(),
        },
    }
}

#[test]
fn an_interrupted_try_is_kept_and_the_slot_runs_again_under_a_new_attempt() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let first = journal.start().unwrap();
    assert_eq!((first.index, first.attempt), (0, 0));
    journal.seal_try(interruption(first.clone())).unwrap();
    let kept = fs::read(dir.path().join("0000.try0.json")).unwrap();
    assert!(journal.verify().unwrap().is_empty());
    assert_eq!(journal.interruptions().unwrap(), 1);

    let again = journal.start().unwrap();
    assert_eq!((again.index, again.attempt), (0, 1));
    assert_ne!(again.dir_name(), first.dir_name());
    journal.seal(record(again.clone())).unwrap();
    // The first try's seal was neither replaced nor consumed by the result.
    assert_eq!(fs::read(dir.path().join("0000.try0.json")).unwrap(), kept);
    assert_eq!(journal.verify().unwrap(), vec![record(again)]);
    drop(journal);
    let reopened = open(dir.path()).unwrap();
    assert_eq!(reopened.verify().unwrap().len(), 1);
    assert_eq!(reopened.interruptions().unwrap(), 1);
}

#[test]
fn a_third_interruption_cannot_be_kept_and_forged_tries_are_refused() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    for expected in 0..2 {
        let slot = journal.start().unwrap();
        assert_eq!(slot.attempt, expected);
        journal.seal_try(interruption(slot)).unwrap();
    }
    let third = journal.start().unwrap();
    assert!(journal.seal_try(interruption(third.clone())).is_err());
    // A completed result is not an interruption and cannot be kept as a try.
    assert!(journal.seal_try(record(third)).is_err());
    drop(journal);

    // A try file whose record was edited, or without its start marker, fails closed on reopening.
    let forged = private_dir();
    let mut journal = open(forged.path()).unwrap();
    let slot = journal.start().unwrap();
    journal.seal_try(interruption(slot)).unwrap();
    drop(journal);
    fs::remove_file(forged.path().join("0000.started")).unwrap();
    assert!(open(forged.path()).is_err());
}

#[test]
fn an_unsealed_retry_is_adopted_on_recovery_as_that_try() {
    let dir = private_dir();
    let mut journal = open(dir.path()).unwrap();
    let slot = journal.start().unwrap();
    journal.seal_try(interruption(slot)).unwrap();
    let retry = journal.start().unwrap();
    assert_eq!(retry.attempt, 1);
    drop(journal);
    let (_, adopted) = recovery_open(dir.path()).unwrap();
    assert_eq!(adopted, Some(retry));
}

#[test]
fn a_journal_slot_that_is_not_a_regular_file_is_an_error_not_a_zero() {
    let dir = private_dir();
    fs::create_dir(dir.path().join("0001.json")).unwrap();
    let handle = fs::File::open(dir.path()).unwrap();

    let error = interruptions_in(&handle).unwrap_err();

    assert!(
        format!("{error:#}").contains("not a regular file"),
        "{error:#}"
    );
}

#[test]
fn a_sealed_result_others_can_read_or_link_is_not_counted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = private_dir();
    let entry = dir.path().join("0001.json");
    fs::write(&entry, b"{}").unwrap();
    let handle = fs::File::open(dir.path()).unwrap();
    let refusal = |handle: &fs::File| format!("{:#}", interruptions_in(handle).unwrap_err());

    fs::set_permissions(&entry, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(refusal(&handle).contains("private to the journal's owner"));

    fs::set_permissions(&entry, fs::Permissions::from_mode(0o600)).unwrap();
    fs::hard_link(&entry, dir.path().join("elsewhere")).unwrap();
    assert!(refusal(&handle).contains("private to the journal's owner"));
}

#[test]
fn a_start_marker_cut_short_before_it_was_named_is_no_attempt() {
    use std::os::unix::fs::PermissionsExt;
    let dir = private_dir();
    let temporary = dir.path().join("0000.started.tmp");
    fs::write(&temporary, b"{\"slot").unwrap();
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(open(dir.path()).is_err());
    let (mut journal, adopted) = recovery_open(dir.path()).unwrap();
    assert_eq!(adopted, None);
    assert!(!temporary.exists());
    assert_eq!(journal.start().unwrap().index, 0);
}
