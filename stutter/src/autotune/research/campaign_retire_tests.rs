use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::autotune::research::{
    ResearchPhase,
    lease::{CampaignFacts, CampaignLease},
};

const NAME: &str = "research-campaign";

fn private(path: &Path) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A real lease walked to `last` through the product's own API inside `<parent>/research-campaign`.
fn campaign(last: Option<ResearchPhase>) -> (tempfile::TempDir, std::path::PathBuf, u32, String) {
    let parent = tempfile::tempdir().unwrap();
    private(parent.path());
    let dir = parent.path().join(NAME);
    std::fs::create_dir(&dir).unwrap();
    private(&dir);
    let mut intent = crate::autotune::research::tests::intent();
    intent.uid = crate::syscall::geteuid();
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
    let (uid, digest) = (intent.uid, intent.digest().unwrap());
    let now = intent.issued_unix_seconds + 1;
    let opened = crate::syscall::open_dir_no_symlinks(&dir).unwrap();
    let mut lease = CampaignLease::create(opened, intent, facts, now, 123, 456).unwrap();
    for phase in [
        ResearchPhase::Preflight,
        ResearchPhase::Prepared,
        ResearchPhase::AwaitSafeWindow,
    ] {
        lease.advance(phase, now).unwrap();
    }
    if let Some(last) = last {
        lease.advance(ResearchPhase::Restoring, now).unwrap();
        lease.advance(last, now).unwrap();
    }
    drop(lease);
    (parent, dir, uid, digest)
}

/// A test elsewhere in this process can fork while the fixture's lease descriptor is still open, and the child holds the
/// lock until it execs, so the one expected-success retirement waits that out.
fn retire_unshared(dir: &Path, uid: u32) -> anyhow::Result<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match retire_settled(dir, uid) {
            Err(error)
                if error.to_string() == "RetirementNeedsAnUnownedCampaign"
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

fn kept(parent: &Path, digest: &str) -> std::path::PathBuf {
    parent.join(retired_name(NAME, digest))
}

#[test]
fn a_settled_completed_or_partial_campaign_is_kept_whole_and_the_active_location_is_released() {
    for last in [
        ResearchPhase::Completed,
        ResearchPhase::Blocked,
        ResearchPhase::Aborted,
    ] {
        let (parent, dir, uid, digest) = campaign(Some(last));
        let before = super::super::inspect(&dir, uid).unwrap();
        assert!(!is_retired(&dir, &digest).unwrap());
        let name = retire_unshared(&dir, uid).unwrap();
        assert_eq!(name, retired_name(NAME, &digest));
        assert!(is_retired(&dir, &digest).unwrap());
        // The active location is an empty private directory again.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
        // The original lease is exactly what was settled, and is re-openable where it was kept.
        let after = super::super::inspect(&kept(parent.path(), &digest), uid).unwrap();
        assert_eq!(after.final_phase, last);
        assert_eq!(after.events, before.events);
        assert_eq!(after.intent_sha256, before.intent_sha256);
        // A second retirement has nothing settled to retire, and re-admitting the same intent is recognizable.
        assert!(retire_settled(&dir, uid).is_err());
    }
}

#[test]
fn an_unsettled_or_owned_or_tampered_campaign_is_refused_and_left_untouched() {
    let (parent, dir, uid, digest) = campaign(None);
    assert!(
        retire_settled(&dir, uid)
            .unwrap_err()
            .to_string()
            .contains("RetirementNeedsAnIntactTerminalLease")
    );
    assert!(!kept(parent.path(), &digest).exists());
    assert!(dir.join("event-0003.json").exists());

    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let lock = File::open(&dir).unwrap();
    assert!(crate::syscall::flock_exclusive_nonblocking(lock.as_fd()));
    assert!(
        retire_settled(&dir, uid).is_err(),
        "a held lock is a live owner"
    );
    drop(lock);
    assert!(!kept(parent.path(), &digest).exists());

    let event = dir.join("event-0003.json");
    let text = std::fs::read_to_string(&event).unwrap();
    std::fs::write(&event, text.replace("prepared", "preflight")).unwrap();
    assert!(
        retire_settled(&dir, uid).is_err(),
        "a broken chain is not settled"
    );
    assert!(!kept(parent.path(), &digest).exists());
}

#[test]
fn a_link_in_the_tree_or_an_existing_archive_of_the_same_intent_refuses_and_changes_nothing() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    std::os::unix::fs::symlink("/etc/passwd", dir.join("evidence-link")).unwrap();
    assert!(retire_settled(&dir, uid).is_err());
    std::fs::remove_file(dir.join("evidence-link")).unwrap();

    std::fs::create_dir(kept(parent.path(), &digest)).unwrap();
    let error = retire_settled(&dir, uid).unwrap_err().to_string();
    assert!(error.contains("ArchiveAlreadyExists"), "{error}");
    assert!(
        dir.join("event-0005.json").exists(),
        "the active campaign is untouched"
    );
}

fn parent_dir(parent: &Path) -> File {
    File::from(crate::syscall::open_dir_no_symlinks(parent).unwrap())
}

fn records(parent: &Path, uid: u32) -> Vec<txn::Txn> {
    txn::read_all(&parent_dir(parent), parent, NAME, uid).unwrap()
}

/// Put a completed retirement back into the state a crash would have left it in: the record says "prepared".
fn as_prepared(parent: &Path, uid: u32) {
    let mut record = records(parent, uid).remove(0);
    record
        .mark(&parent_dir(parent), NAME, txn::State::Prepared)
        .unwrap();
}

#[test]
fn a_retirement_records_its_intention_first_and_its_completion_last() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let original = std::fs::metadata(&dir).unwrap();
    retire_settled(&dir, uid).unwrap();
    let record = records(parent.path(), uid).remove(0);
    assert_eq!(record.state, txn::State::Completed);
    assert_eq!(record.kind, txn::Kind::TerminalLease);
    assert_eq!(record.intent_sha256, digest);
    assert_eq!(record.destination, retired_name(NAME, &digest));
    // It names the very directory that left, and that directory is what the archive now is.
    let beside = std::fs::metadata(parent.path()).unwrap();
    assert!(record.is_dir(
        &std::fs::metadata(kept(parent.path(), &digest)).unwrap(),
        &beside
    ));
    assert_eq!(
        (record.dir_device, record.dir_inode),
        (original.dev(), original.ino())
    );
    // The active location is a different, empty directory.
    assert!(!record.is_dir(&std::fs::metadata(&dir).unwrap(), &beside));
}

#[test]
fn a_crash_before_anything_moved_leaves_the_campaign_and_abandons_the_record() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let meta = std::fs::metadata(&dir).unwrap();
    let record = txn::Txn::new(
        txn::Kind::TerminalLease,
        (&digest, 5),
        &meta,
        &retired_name(NAME, &digest),
    );
    record.prepare(&parent_dir(parent.path()), NAME).unwrap();
    assert!(!finish_interrupted(&dir, uid).unwrap());
    assert!(
        dir.join("event-0005.json").exists(),
        "the campaign is untouched"
    );
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Abandoned);
    // The explicit retry transition lets the very same retirement run again: Abandoned -> Prepared -> Completed.
    retire_settled(&dir, uid).unwrap();
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Completed);
    assert!(
        kept(parent.path(), &digest)
            .join("event-0005.json")
            .exists()
    );
}

#[test]
fn an_abandoned_record_for_other_evidence_is_never_retried() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let meta = std::fs::metadata(&dir).unwrap();
    let mut record = txn::Txn::new(
        txn::Kind::TerminalLease,
        (&digest, 5),
        &meta,
        &retired_name(NAME, &digest),
    );
    record.binding_sha256 = Some("a".repeat(64));
    record.prepare(&parent_dir(parent.path()), NAME).unwrap();
    assert!(!finish_interrupted(&dir, uid).unwrap());
    let error = retire_settled(&dir, uid).unwrap_err().to_string();
    assert!(error.contains("RetirementRecordNotRetryable"), "{error}");
    assert!(dir.join("event-0005.json").exists(), "nothing moved");
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Abandoned);
}

#[test]
fn a_crash_after_keeping_is_finished_from_the_record_whether_the_location_is_missing_or_recreated_empty()
 {
    // The empty active location was never made.
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    retire_settled(&dir, uid).unwrap();
    as_prepared(parent.path(), uid);
    std::fs::remove_dir(&dir).unwrap();
    assert!(finish_interrupted(&dir, uid).unwrap());
    assert_eq!(std::fs::metadata(&dir).unwrap().mode() & 0o777, 0o700);
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Completed);
    assert!(
        !finish_interrupted(&dir, uid).unwrap(),
        "finished once and only once"
    );
    assert!(
        kept(parent.path(), &digest)
            .join("event-0005.json")
            .exists()
    );

    // A reboot's tmpfiles recreated it empty before the controller looked: the record, not the empty directory, settles it.
    let (parent, dir, uid, _) = campaign(Some(ResearchPhase::Blocked));
    retire_settled(&dir, uid).unwrap();
    as_prepared(parent.path(), uid);
    assert!(finish_interrupted(&dir, uid).unwrap());
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Completed);
}

#[test]
fn a_sibling_that_merely_has_the_right_name_proves_nothing() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    // Nobody recorded a retirement, yet a directory with the retired name exists and the active location is gone.
    std::fs::create_dir(kept(parent.path(), &digest)).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(!finish_interrupted(&dir, uid).unwrap());
    assert!(
        !dir.exists(),
        "no location is made on the strength of a name"
    );
}

#[test]
fn a_record_that_matches_neither_the_campaign_nor_its_archive_is_an_error() {
    // The active location holds something after the archive was kept.
    let (parent, dir, uid, _) = campaign(Some(ResearchPhase::Completed));
    retire_settled(&dir, uid).unwrap();
    as_prepared(parent.path(), uid);
    std::fs::write(dir.join("stray"), b"x").unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());
    assert_eq!(records(parent.path(), uid)[0].state, txn::State::Prepared);

    // The archive was replaced by another directory.
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    retire_settled(&dir, uid).unwrap();
    as_prepared(parent.path(), uid);
    let archive = kept(parent.path(), &digest);
    std::fs::remove_dir_all(&archive).unwrap();
    std::fs::create_dir(&archive).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());

    // The archive is the right directory but no longer the intact chain.
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    retire_settled(&dir, uid).unwrap();
    as_prepared(parent.path(), uid);
    let event = kept(parent.path(), &digest).join("event-0003.json");
    let text = std::fs::read_to_string(&event).unwrap();
    std::fs::write(&event, text.replace("prepared", "preflight")).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());

    // Neither the campaign nor the archive exists.
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let record = txn::Txn::new(
        txn::Kind::TerminalLease,
        (&digest, 5),
        &std::fs::metadata(&dir).unwrap(),
        &retired_name(NAME, &digest),
    );
    record.prepare(&parent_dir(parent.path()), NAME).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());
}

#[test]
fn a_malformed_or_foreign_record_is_refused_not_trusted() {
    let (parent, dir, uid, digest) = campaign(Some(ResearchPhase::Completed));
    let path = parent.path().join(txn::file_name(NAME, &digest));
    std::fs::write(&path, b"not json").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());
    // A well-formed record under another intent's file name.
    let record = txn::Txn::new(
        txn::Kind::TerminalLease,
        (&"f".repeat(64), 5),
        &std::fs::metadata(&dir).unwrap(),
        &retired_name(NAME, &"f".repeat(64)),
    );
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());
    // A record readable by others is not private.
    std::fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(finish_interrupted(&dir, uid).is_err());
}

#[test]
fn an_archive_that_cannot_be_looked_up_is_an_error_and_never_read_as_absent() {
    let (_parent, dir, _, digest) = campaign(Some(ResearchPhase::Completed));
    assert!(!is_retired(&dir, &digest).unwrap());
    // `/proc/version` is a file, so nothing can be looked up beneath it: not "not found", but unknown.
    assert!(is_retired(Path::new("/proc/version/x/research-campaign"), &digest).is_err());
}

#[test]
fn a_retirement_interrupted_by_a_reboot_is_finished_though_the_device_was_renumbered() {
    for (field, finishes) in [("dir_device", true), ("dir_inode", false)] {
        let (parent, dir, uid, _) = campaign(Some(ResearchPhase::Completed));
        retire_settled(&dir, uid).unwrap();
        as_prepared(parent.path(), uid);
        let record = std::fs::read_dir(parent.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|path| path.to_string_lossy().contains(".retiring-"))
            .unwrap();
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        value[field] = (value[field].as_u64().unwrap() + 1).into();
        std::fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
        assert_eq!(finish_interrupted(&dir, uid).is_ok(), finishes, "{field}");
    }
}
