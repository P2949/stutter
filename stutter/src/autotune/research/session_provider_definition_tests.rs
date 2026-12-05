use std::os::unix::fs::PermissionsExt;

use super::*;

#[test]
fn recovery_refuses_the_previous_definition_digest_schema() {
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("session.json");
    let uid = crate::syscall::geteuid();
    let process = OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    };
    write_record(
        &record_path,
        vec![],
        vec![],
        uid,
        boot_id().unwrap(),
        process_definition_sha256(std::slice::from_ref(&process), uid).unwrap(),
    );
    let mut previous: Left = serde_json::from_slice(&std::fs::read(&record_path).unwrap()).unwrap();
    previous.version = RECORD_VERSION - 1;
    std::fs::write(&record_path, serde_json::to_vec(&previous).unwrap()).unwrap();

    assert!(
        CommandSession::new(vec![process], uid)
            .unwrap()
            .with_record(record_path.clone())
            .is_err()
    );
    assert!(
        record_path.exists(),
        "ambiguous prior recovery is preserved"
    );
}

#[test]
fn recovery_record_is_bound_to_the_exact_attempt_and_session() {
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("session.json");
    let marker = dir.path().join("still-owned");
    std::fs::write(&marker, b"owned").unwrap();
    let uid = crate::syscall::geteuid();
    let binding = AttemptBinding {
        study_sha256: "a".repeat(64),
        context_sha256: "b".repeat(64),
        slot_index: 7,
        attempt: 1,
        work_unit_id: "route-1".into(),
        work_unit_definition_sha256: "c".repeat(64),
        session_id: "isolated-session-11".into(),
    };
    let mut original = CommandSession::new(vec![holds(dir.path(), "owned.sh", &marker)], uid)
        .unwrap()
        .defer_record(record_path.clone());
    original.bind_attempt(binding.clone()).unwrap();
    original.record = Some(RecoveryRecord::open(&record_path, uid).unwrap());
    original.stuck_paths.push(marker.clone());
    original.persist().unwrap();

    let mut retry = CommandSession::new(vec![holds(dir.path(), "owned.sh", &marker)], uid).unwrap();
    let mut wrong = binding;
    wrong.attempt = 2;
    retry.bind_attempt(wrong).unwrap();
    assert_eq!(
        retry.attach_record(record_path),
        Err("LongSessionTeardownUnproven")
    );
    assert!(marker.exists());
}

#[test]
fn recovery_record_refuses_a_changed_owned_process_definition() {
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("session.json");
    let marker = dir.path().join("still-owned");
    std::fs::write(&marker, b"owned").unwrap();
    let uid = crate::syscall::geteuid();
    let binding = AttemptBinding {
        study_sha256: "a".repeat(64),
        context_sha256: "b".repeat(64),
        slot_index: 7,
        attempt: 1,
        work_unit_id: "route-1".into(),
        work_unit_definition_sha256: "c".repeat(64),
        session_id: "isolated-session-11".into(),
    };
    let original_process = holds(dir.path(), "owned.sh", &marker);
    let mut original = CommandSession::new(vec![original_process], uid)
        .unwrap()
        .defer_record(record_path.clone());
    original.bind_attempt(binding.clone()).unwrap();
    original.record = Some(RecoveryRecord::open(&record_path, uid).unwrap());
    original.stuck_paths.push(marker.clone());
    original.persist().unwrap();

    let changed_process = OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: Some(marker.clone()),
    };
    let mut retry = CommandSession::new(vec![changed_process], uid).unwrap();
    retry.bind_attempt(binding).unwrap();
    assert_eq!(
        retry.attach_record(record_path),
        Err("LongSessionTeardownUnproven")
    );
    assert!(
        marker.exists(),
        "mismatched launch identity authorizes no cleanup"
    );
}

#[test]
fn recovery_record_refuses_replaced_executable_bytes_at_the_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("session.json");
    let marker = dir.path().join("still-owned");
    std::fs::write(&marker, b"owned").unwrap();
    let uid = crate::syscall::geteuid();
    let original_process = holds(dir.path(), "owned-helper.sh", &marker);
    let executable = std::path::PathBuf::from(&original_process.argv[0]);
    let mut original = CommandSession::new(vec![original_process.clone()], uid)
        .unwrap()
        .defer_record(record_path.clone());
    original.record = Some(RecoveryRecord::open(&record_path, uid).unwrap());
    original.stuck_paths.push(marker.clone());
    original.persist().unwrap();

    // Keep the exact argv and ready path, but replace what would execute from that pathname.
    std::fs::write(&executable, b"#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut restarted = CommandSession::new(vec![original_process], uid).unwrap();
    assert_eq!(
        restarted.attach_record(record_path),
        Err("LongSessionTeardownUnproven")
    );
    assert!(marker.exists(), "changed executable authorizes no cleanup");
}

#[test]
fn recovery_record_refuses_a_replaced_executable_inode_with_identical_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let record_path = dir.path().join("session.json");
    let marker = dir.path().join("still-owned");
    std::fs::write(&marker, b"owned").unwrap();
    let uid = crate::syscall::geteuid();
    let process = holds(dir.path(), "owned-helper.sh", &marker);
    let executable = std::path::PathBuf::from(&process.argv[0]);
    let original_bytes = std::fs::read(&executable).unwrap();
    let mut original = CommandSession::new(vec![process.clone()], uid)
        .unwrap()
        .defer_record(record_path.clone());
    original.record = Some(RecoveryRecord::open(&record_path, uid).unwrap());
    original.stuck_paths.push(marker.clone());
    original.persist().unwrap();

    let replacement = dir.path().join("replacement.sh");
    std::fs::write(&replacement, original_bytes).unwrap();
    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::rename(replacement, &executable).unwrap();
    let mut restarted = CommandSession::new(vec![process], uid).unwrap();
    assert_eq!(
        restarted.attach_record(record_path),
        Err("LongSessionTeardownUnproven")
    );
    assert!(
        marker.exists(),
        "a new executable inode authorizes no cleanup"
    );
}

#[test]
fn an_executable_changed_after_configuration_is_not_spawned() {
    let dir = tempfile::tempdir().unwrap();
    let executable = std::path::PathBuf::from(script(dir.path(), "configured-helper.sh", "exit 0"));
    let executed = dir.path().join("executed");
    let process = OwnedProcess {
        argv: vec![executable.to_string_lossy().into_owned()],
        wait_for: None,
    };
    let mut session = CommandSession::new(vec![process], crate::syscall::geteuid()).unwrap();
    std::fs::write(
        &executable,
        format!("#!/bin/sh\ntouch {}\n", executed.display()),
    )
    .unwrap();
    std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert_eq!(session.start(), Err("LongSessionTeardownUnproven"));
    assert!(session.children.is_empty());
    assert!(
        !executed.exists(),
        "changed helper content was never executed"
    );
}
