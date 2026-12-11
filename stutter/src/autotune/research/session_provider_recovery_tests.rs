use super::*;

#[test]
fn a_repeated_stop_does_not_erase_an_unsettled_obligation() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("replaced-ready-path");
    std::fs::write(&blocker, b"somebody else's").unwrap();
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![test_program(dir.path())],
            wait_for: None,
        }],
        crate::syscall::geteuid(),
    )
    .unwrap();
    session.stuck_paths.push(blocker.clone());
    assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
    assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
    std::fs::remove_file(&blocker).unwrap();
    assert_eq!(session.stop(), Ok(()));
}
/// What a crash left behind is read back from its record and settled by identity; an unreadable record refuses.
#[test]
fn an_unsettled_descendant_a_crash_left_is_reconciled_from_its_record() {
    let dir = tempfile::tempdir().unwrap();
    let mut orphan = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let identity = *readiness::descendants(std::process::id())
        .unwrap()
        .iter()
        .find(|(pid, _)| *pid == orphan.id())
        .unwrap();
    let record = dir.path().join("session.cleanup.json");
    let uid = crate::syscall::geteuid();
    let process = || OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    };
    write_record(
        &record,
        vec![],
        vec![identity],
        uid,
        boot_id().unwrap(),
        process_definition_sha256(&[process()], uid).unwrap(),
    );
    let mut session = CommandSession::new(vec![process()], uid)
        .unwrap()
        .with_record(record.clone())
        .unwrap();
    assert_eq!(session.escaped, vec![identity], "read back, by identity");
    assert_eq!(session.stop(), Ok(()));
    assert!(orphan.wait().is_ok(), "ended by the reconciliation");
    assert!(!record.exists(), "settled, so nothing is owed any more");
    std::fs::write(&record, b"not json").unwrap();
    assert!(
        CommandSession::new(vec![process()], uid)
            .unwrap()
            .with_record(record)
            .is_err()
    );
}

pub(super) fn write_record(
    path: &std::path::Path,
    active: Vec<readiness::Identity>,
    escaped: Vec<readiness::Identity>,
    uid: u32,
    boot: String,
    process_definition_sha256: String,
) {
    let left = Left {
        version: RECORD_VERSION,
        boot_id: boot,
        uid,
        planned: false,
        active,
        escaped,
        ready: vec![],
        stuck_paths: vec![],
        leftover: vec![],
        process_definition_sha256,
        cgroup: None,
        removed: None,
        binding: None,
    };
    std::fs::write(path, serde_json::to_vec(&left).unwrap()).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn recovery_of_an_unsettled_ready_path_refuses_to_start_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let (ready, record) = (dir.path().join("ready"), dir.path().join("session.json"));
    std::fs::write(&ready, b"prior session object").unwrap();
    let (device, inode) = identity(&ready).unwrap();
    let uid = crate::syscall::geteuid();
    let processes = vec![OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: Some(ready.clone()),
    }];
    let left = Left {
        version: RECORD_VERSION,
        boot_id: boot_id().unwrap(),
        uid,
        planned: false,
        active: vec![],
        escaped: vec![],
        ready: vec![(ready.clone(), device, inode)],
        stuck_paths: vec![],
        leftover: vec![],
        process_definition_sha256: process_definition_sha256(&processes, uid).unwrap(),
        cgroup: None,
        removed: None,
        binding: None,
    };
    std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();

    let mut restarted = CommandSession::new(processes, uid)
        .unwrap()
        .with_record(record)
        .unwrap();
    assert_eq!(restarted.start(), Err("LongSessionReadyPathReplaced"));
    assert!(restarted.children.is_empty(), "no new process was exposed");
    assert_eq!(std::fs::read(&ready).unwrap(), b"prior session object");
}

pub(super) fn holds(dir: &std::path::Path, name: &str, ready: &std::path::Path) -> OwnedProcess {
    OwnedProcess {
        argv: vec![script(
            dir,
            name,
            &format!("exec 3> {}\nexec sleep 30", ready.display()),
        )],
        wait_for: Some(ready.to_path_buf()),
    }
}

fn orphan() -> (std::process::Child, readiness::Identity) {
    let child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let identity = readiness::identity_of(child.id()).unwrap();
    (child, identity)
}

/// A crash after a start and before any stop: the leaders were written down when they started, and the next run finds them
/// alive by identity and ends them before it starts anything.
#[test]
fn a_crash_after_the_start_is_found_by_the_record_it_left_and_settled() {
    let dir = tempfile::tempdir().unwrap();
    let (ready, record) = (dir.path().join("ready"), dir.path().join("s.cleanup.json"));
    let uid = crate::syscall::geteuid();
    let mut session = CommandSession::new(vec![holds(dir.path(), "h.sh", &ready)], uid)
        .unwrap()
        .with_record(record.clone())
        .unwrap();
    session.start().unwrap();
    let leader = session.children[0].id();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    assert_eq!(written["active"][0][0], leader, "written down while it ran");
    assert_eq!(written["uid"], uid);
    // The controller dies without stopping anything.
    drop(session.record.take());
    std::mem::forget(session);
    assert!(readiness::identity_of(leader).is_some(), "still running");
    let mut next = CommandSession::new(vec![holds(dir.path(), "h.sh", &ready)], uid)
        .unwrap()
        .with_record(record.clone())
        .unwrap();
    assert_eq!(next.escaped.len(), 1, "taken back by identity");
    assert!(
        next.start().is_err(),
        "the path it made is still in the way until settled"
    );
    assert!(
        readiness::identity_of(leader).is_none(),
        "ended by the reconciliation"
    );
}

#[test]
fn a_record_of_another_boot_authorizes_no_signal_and_does_not_block_a_new_session() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    let uid = crate::syscall::geteuid();
    let (mut other, identity) = orphan();
    write_record(
        &record,
        vec![identity],
        vec![],
        uid,
        "another-boot".into(),
        process_definition_sha256(
            &[OwnedProcess {
                argv: vec![test_program(dir.path())],
                wait_for: None,
            }],
            uid,
        )
        .unwrap(),
    );
    let session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![test_program(dir.path())],
            wait_for: None,
        }],
        uid,
    )
    .unwrap()
    .with_record(record.clone());
    assert!(session.is_ok());
    assert!(!record.exists(), "nothing of another boot is still owed");
    assert!(
        readiness::identity_of(other.id()).is_some(),
        "not signalled"
    );
    other.kill().unwrap();
    other.wait().unwrap();
}

#[test]
fn recovery_refuses_a_replaced_cgroup_generation_without_touching_the_replacement() {
    use std::os::unix::fs::MetadataExt;

    let dir = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let path = parent.path().join(format!(
        "{}fixture",
        crate::autotune::research::pressure_control::owned_load::load_cgroup::PREFIX
    ));
    std::fs::create_dir(&path).unwrap();
    let original = std::fs::metadata(&path).unwrap();
    let displaced = parent.path().join("displaced-generation");
    std::fs::rename(&path, &displaced).unwrap();
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("foreign-marker"), b"preserve").unwrap();

    let record = dir.path().join("session.json");
    let uid = crate::syscall::geteuid();
    let process = OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    };
    let mut left: serde_json::Value = serde_json::from_slice(&{
        let value = Left {
            version: RECORD_VERSION,
            boot_id: boot_id().unwrap(),
            uid,
            planned: false,
            active: vec![],
            escaped: vec![],
            ready: vec![],
            stuck_paths: vec![],
            leftover: vec![],
            process_definition_sha256: process_definition_sha256(
                std::slice::from_ref(&process),
                uid,
            )
            .unwrap(),
            cgroup: None,
            removed: None,
            binding: None,
        };
        serde_json::to_vec(&value).unwrap()
    })
    .unwrap();
    left["cgroup"] = serde_json::json!({
        "path": path,
        "device": original.dev(),
        "inode": original.ino(),
    });
    std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();

    let result = CommandSession::new(vec![process], uid)
        .unwrap()
        .with_test_cgroup_parent(parent.path().to_path_buf())
        .with_record(record);
    assert!(matches!(result, Err("LongSessionTeardownUnproven")));
    assert_eq!(
        std::fs::read(path.join("foreign-marker")).unwrap(),
        b"preserve"
    );
    assert!(displaced.exists());
}

#[test]
fn a_foreign_oversized_legacy_or_unknown_record_refuses_and_is_left_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    let uid = crate::syscall::geteuid();
    let attempt = || {
        CommandSession::new(
            vec![OwnedProcess {
                argv: vec![test_program(dir.path())],
                wait_for: None,
            }],
            uid,
        )
        .unwrap()
        .with_record(record.clone())
        .map(|_| ())
    };
    write_record(
        &record,
        vec![],
        vec![],
        uid + 1,
        boot_id().unwrap(),
        process_definition_sha256(
            &[OwnedProcess {
                argv: vec![test_program(dir.path())],
                wait_for: None,
            }],
            uid,
        )
        .unwrap(),
    );
    assert!(attempt().is_err(), "another user's");
    std::fs::write(&record, br#"{"escaped":[],"stuck_paths":[]}"#).unwrap();
    assert!(attempt().is_err(), "legacy shape is ambiguous");
    std::fs::write(&record, vec![b' '; MAX_RECORD_BYTES as usize + 1]).unwrap();
    assert!(attempt().is_err(), "oversized");
    assert!(record.exists(), "never erased by a refusal");
}

#[test]
fn a_record_that_cannot_be_made_durable_stops_the_start() {
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let ready = dir.path().join("ready");
    let mut session = CommandSession::new(vec![holds(dir.path(), "h.sh", &ready)], uid)
        .unwrap()
        .defer_record(dir.path().join("missing-directory").join("s.cleanup.json"));
    assert_eq!(session.start(), Err("LongSessionTeardownUnproven"));
    assert!(
        session.children.is_empty(),
        "nothing is left running on an unwritten record"
    );
}

#[test]
fn configuring_a_session_leaves_recovery_until_start() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    std::fs::write(&record, b"unreadable record").unwrap();
    let configured = || {
        CommandSession::new(
            vec![OwnedProcess {
                argv: vec![test_program(dir.path())],
                wait_for: None,
            }],
            crate::syscall::geteuid(),
        )
        .unwrap()
        .defer_record(record.clone())
    };
    drop(configured());
    assert_eq!(std::fs::read(&record).unwrap(), b"unreadable record");
    let mut session = configured();
    for _ in 0..2 {
        assert_eq!(session.start(), Err("LongSessionTeardownUnproven"));
        assert!(session.children.is_empty());
    }
}

#[test]
fn the_recovery_directory_has_only_one_owner() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    let uid = crate::syscall::geteuid();
    let first = RecoveryRecord::open(&record, uid).unwrap();
    assert!(RecoveryRecord::open(&record, uid).is_err());
    drop(first);
    assert!(RecoveryRecord::open(&record, uid).is_ok());
}

#[test]
fn a_record_is_replaced_atomically_and_never_unlinked_first() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    let recovery = RecoveryRecord::open(&record, crate::syscall::geteuid()).unwrap();
    recovery.write(b"one").unwrap();
    std::fs::write(
        dir.path().join(".s.cleanup.json.tmp"),
        b"partial replacement",
    )
    .unwrap();
    std::fs::set_permissions(
        dir.path().join(".s.cleanup.json.tmp"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(
        std::fs::read(&record).unwrap(),
        b"one",
        "a crash during replacement leaves the previous complete record"
    );
    drop(recovery);
    let restarted = RecoveryRecord::open(&record, crate::syscall::geteuid()).unwrap();
    restarted.write(b"two").unwrap();
    assert_eq!(std::fs::read(&record).unwrap(), b"two");
    assert!(
        !dir.path().join(".s.cleanup.json.tmp").exists(),
        "no temporary left"
    );
}
