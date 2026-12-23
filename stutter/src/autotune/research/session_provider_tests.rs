use std::os::unix::fs::PermissionsExt;

use recovery_tests::{holds, write_record};

use super::*;

fn test_program(dir: &std::path::Path) -> String {
    script(dir, "test-program.sh", "exit 0")
}

/// Writes an executable script through a child, so this process never holds a write descriptor to it: a parallel test's
/// `fork` would inherit one and make the first `exec` fail with `ETXTBSY`.
fn script(dir: &std::path::Path, name: &str, body: &str) -> String {
    let path = dir.join(name);
    let mut writer = std::process::Command::new("sh")
        .args(["-c", "cat > \"$0\""])
        .arg(&path)
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut writer.stdin.take().unwrap(),
        format!("#!/bin/sh\n{body}\n").as_bytes(),
    )
    .unwrap();
    assert!(writer.wait().unwrap().success());
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn the_sessions_processes_start_in_order_are_owned_and_all_end_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (first, second) = (dir.path().join("compositor"), dir.path().join("socket"));
    let process = |name: &str, ready: &std::path::Path| OwnedProcess {
        argv: vec![script(
            dir.path(),
            name,
            &format!("exec 3> {}\nexec sleep 30", ready.display()),
        )],
        wait_for: Some(ready.to_path_buf()),
    };
    let uid = crate::syscall::geteuid();
    let mut session = CommandSession::new(
        vec![
            process("compositor.sh", &first),
            process("helper.sh", &second),
        ],
        uid,
    )
    .unwrap();
    assert!(!session.owns(std::process::id()));
    session.start().unwrap();
    let pids: Vec<u32> = session.children.iter().map(Child::id).collect();
    assert!(pids.iter().all(|&pid| session.owns(pid)));
    assert!(!session.owns(std::process::id()));
    // Starting a running session starts nothing more.
    session.start().unwrap();
    assert_eq!(session.children.len(), 2);
    assert_eq!(session.stop(), Ok(()), "proven down");
    assert!(!first.exists() && !second.exists());
    assert!(
        pids.iter()
            .all(|pid| !std::path::Path::new(&format!("/proc/{pid}")).exists()),
        "reaped"
    );
}

#[test]
#[ignore = "requires a caller-owned delegated user scope"]
fn a_session_process_is_confined_before_exec_and_settled_as_one_cgroup() {
    let dir = tempfile::tempdir().unwrap();
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").unwrap();
    let relative = cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))
        .unwrap()
        .trim_start_matches('/');
    let parent = std::path::Path::new("/sys/fs/cgroup").join(relative);
    let command = OwnedProcess {
        argv: vec![script(dir.path(), "session-child", "exec sleep 30")],
        wait_for: None,
    };
    let mut session = CommandSession::new(vec![command], crate::syscall::geteuid())
        .unwrap()
        .defer_record(dir.path().join("session.json"))
        .with_test_cgroup_parent(parent.clone());
    let binding = AttemptBinding {
        study_sha256: "1".repeat(64),
        context_sha256: "2".repeat(64),
        slot_index: 3,
        attempt: 0,
        work_unit_id: "restart-fixture".into(),
        work_unit_definition_sha256: "3".repeat(64),
        session_id: "isolated-fixture-session".into(),
    };
    session.bind_attempt(binding.clone()).unwrap();
    session.start().unwrap();
    let child = session.children[0].id();
    let child_identity = readiness::identity_of(child).unwrap();
    let cgroup_identity = session.cgroup.as_ref().unwrap().identity().unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("session.json")).unwrap()).unwrap();
    assert_eq!(record["version"], RECORD_VERSION);
    assert_eq!(record["active"][0][0], child);
    assert_eq!(
        record["cgroup"]["path"],
        cgroup_identity.path.to_str().unwrap()
    );
    assert_eq!(record["cgroup"]["device"], cgroup_identity.device);
    assert_eq!(record["cgroup"]["inode"], cgroup_identity.inode);
    session
        .cgroup
        .as_ref()
        .unwrap()
        .verify_member(child)
        .unwrap();
    // Simulate process death after a real confined child started: leave its durable record and group behind.
    drop(session.record.take());
    std::mem::forget(session);
    // After a real crash init reaps the orphan; here this process is its parent, so reap it once recovery kills it, or the zombie keeps
    // the group populated.
    let reaper = std::thread::spawn(move || {
        let mut status = 0;
        // SAFETY: waitpid on a child of this process with a valid status pointer.
        unsafe { libc::waitpid(child as libc::pid_t, &mut status, 0) }
    });
    let mut restarted = CommandSession::new(
        vec![OwnedProcess {
            // The same owned program: a record binds the exact definition it was written for.
            argv: vec![
                dir.path()
                    .join("session-child")
                    .to_str()
                    .unwrap()
                    .to_owned(),
            ],
            wait_for: None,
        }],
        crate::syscall::geteuid(),
    )
    .unwrap()
    .with_test_cgroup_parent(parent);
    restarted.bind_attempt(binding).unwrap();
    restarted = restarted
        .with_record(dir.path().join("session.json"))
        .unwrap();
    reaper.join().unwrap();
    assert!(!readiness::alive(child_identity));
    assert!(
        restarted.children.is_empty(),
        "reconciliation starts no process"
    );
    restarted.start().unwrap();
    let replacement = restarted.children[0].id();
    assert_ne!(replacement, child);
    assert!(restarted.cgroup.as_ref().unwrap().identity().is_some());
    assert_eq!(restarted.stop(), Ok(()));
    assert!(!readiness::alive(child_identity));
}

#[test]
fn a_ready_path_that_was_replaced_is_left_alone_and_the_teardown_is_not_proven() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![script(
                dir.path(),
                "holds.sh",
                &format!("exec 3> {}\nexec sleep 30", ready.display()),
            )],
            wait_for: Some(ready.clone()),
        }],
        crate::syscall::geteuid(),
    )
    .unwrap();
    session.start().unwrap();
    // Somebody else put another file where the session's was.
    std::fs::remove_file(&ready).unwrap();
    std::fs::write(&ready, b"theirs").unwrap();
    assert_eq!(session.stop(), Err("LongSessionReadyPathReplaced"));
    assert_eq!(std::fs::read(&ready).unwrap(), b"theirs", "not unlinked");
    assert!(
        session.children.is_empty(),
        "the processes are down all the same"
    );
}

#[test]
fn recovery_retires_only_the_original_ready_path_after_its_cgroup_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    let exact = dir.path().join("exact-ready");
    let replaced = dir.path().join("replaced-ready");
    std::fs::write(&exact, b"owned").unwrap();
    std::fs::write(&replaced, b"original").unwrap();
    let exact_identity = identity(&exact).unwrap();
    let replaced_identity = identity(&replaced).unwrap();
    std::fs::remove_file(&replaced).unwrap();
    std::fs::write(&replaced, b"foreign").unwrap();

    let obligations = recover_ready_paths(
        vec![
            (exact.clone(), exact_identity.0, exact_identity.1),
            (replaced.clone(), replaced_identity.0, replaced_identity.1),
        ],
        true,
    );

    assert!(
        !exact.exists(),
        "the stale path from the settled generation is retired"
    );
    assert_eq!(std::fs::read(&replaced).unwrap(), b"foreign");
    assert_eq!(obligations, [replaced]);
}

#[test]
fn recovery_keeps_an_exact_ready_path_until_its_cgroup_is_settled() {
    let dir = tempfile::tempdir().unwrap();
    let ready = dir.path().join("ready");
    std::fs::write(&ready, b"owned").unwrap();
    let (device, inode) = identity(&ready).unwrap();

    assert_eq!(
        recover_ready_paths(vec![(ready.clone(), device, inode)], false),
        std::slice::from_ref(&ready)
    );
    assert_eq!(std::fs::read(&ready).unwrap(), b"owned");
}

#[test]
fn what_a_session_process_forked_ends_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (noted, ready) = (dir.path().join("forked"), dir.path().join("ready"));
    let body = format!(
        "sleep 30 &\necho $! > {}\nexec 3> {}\nexec sleep 30",
        noted.display(),
        ready.display()
    );
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![script(dir.path(), "forks.sh", &body)],
            wait_for: Some(ready),
        }],
        crate::syscall::geteuid(),
    )
    .unwrap();
    session.start().unwrap();
    let forked: u32 = std::fs::read_to_string(&noted)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Gone, or a zombie its new parent has yet to reap.
    let running = || {
        std::fs::read_to_string(format!("/proc/{forked}/stat")).is_ok_and(|stat| {
            stat.rsplit_once(')')
                .is_some_and(|(_, rest)| !rest.trim_start().starts_with('Z'))
        })
    };
    assert!(running());
    assert_eq!(session.stop(), Ok(()));
    let began = Instant::now();
    while running() && began.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!running(), "the forked process outlived the session");
}

#[test]
fn a_ready_path_nobody_of_the_process_holds_is_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ready");
    std::fs::write(&path, b"").unwrap();
    // This test process holds nothing at the path, and its group is not the file's maker.
    assert!(!readiness::ready(&path, std::process::id()));
    let held = std::fs::File::open(&path).unwrap();
    let group = own_group();
    assert!(readiness::ready(&path, group), "held by our own group");
    drop(held);
    assert!(!readiness::ready(&path, group));
}

fn own_group() -> u32 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    stat.rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(2)
        .unwrap()
        .parse()
        .unwrap()
}

#[test]
fn a_process_that_never_gets_ready_leaves_nothing_running() {
    let dir = tempfile::tempdir().unwrap();
    let uid = crate::syscall::geteuid();
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![script(dir.path(), "dies.sh", "exit 1")],
            wait_for: Some(dir.path().join("never")),
        }],
        uid,
    )
    .unwrap();
    assert_eq!(session.start(), Err("LongSessionOwnedProcessDidNotStart"));
    assert!(session.children.is_empty());
    for bad in [
        Vec::new(),
        vec![OwnedProcess {
            argv: vec!["relative".into()],
            wait_for: None,
        }],
    ] {
        assert!(CommandSession::new(bad, uid).is_err());
    }
}

/// A descendant that leaves the group by its own `setsid` is still named by its ancestry while the leader runs: it is
/// ended by identity and shown gone, instead of surviving the teardown unseen.
#[test]
fn a_descendant_that_left_the_group_is_ended_and_shown_gone() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("escaped.pid");
    let body = format!(
        "setsid sh -c 'echo $$ > {}; exec sleep 60' &\nexec sleep 60",
        pidfile.display()
    );
    let leader = script(dir.path(), "leader", &body);
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![leader],
            wait_for: None,
        }],
        crate::syscall::geteuid(),
    )
    .unwrap();
    session.start().unwrap();
    // The shell creates the file before it writes the pid into it: wait for the number, not the file.
    let began = Instant::now();
    let read_pid =
        || -> Option<u32> { std::fs::read_to_string(&pidfile).ok()?.trim().parse().ok() };
    while read_pid().is_none() && began.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let escaped: u32 = read_pid().expect("the escaped descendant never wrote its pid");
    assert!(std::path::Path::new(&format!("/proc/{escaped}")).exists());
    assert_eq!(session.stop(), Ok(()));
    let began = Instant::now();
    while std::path::Path::new(&format!("/proc/{escaped}")).exists()
        && began.elapsed() < Duration::from_secs(5)
    {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!std::path::Path::new(&format!("/proc/{escaped}")).exists());
}

/// A stop that could not settle something is not erased by the next stop finding nothing left to stop.
#[path = "session_provider_recovery_tests.rs"]
mod recovery_tests;

#[path = "session_provider_recovery_write_tests.rs"]
mod recovery_write_tests;

#[path = "session_provider_interrupted_start_tests.rs"]
mod interrupted_start_tests;

#[path = "session_provider_definition_tests.rs"]
mod definition_tests;

#[path = "session_provider_retire_tests.rs"]
mod retire_tests;

#[path = "session_provider_settle_tests.rs"]
mod settle_tests;

#[path = "session_provider_durable_recovery_tests.rs"]
mod durable_recovery_tests;

/// A helper that died by itself leaves what it forked unknown; stopping again is not proof.
#[test]
fn a_dead_helper_keeps_the_teardown_unproven_however_often_it_is_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let mut session = CommandSession::new(
        vec![OwnedProcess {
            argv: vec![test_program(dir.path())],
            wait_for: None,
        }],
        crate::syscall::geteuid(),
    )
    .unwrap();
    session.start().unwrap();
    let began = std::time::Instant::now();
    while session.all_running() {
        assert!(began.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(session.stop(), Err("LongSessionTeardownUnproven"));
    assert_eq!(session.stop(), Err("LongSessionTeardownUnproven"));
}

/// No process or group survives a reboot, so a record naming only a group is not acted on.
#[test]
fn a_group_recorded_in_another_boot_is_left_untouched_and_does_not_block() {
    let dir = tempfile::tempdir().unwrap();
    let group = dir.path().join("recorded-group");
    std::fs::create_dir(&group).unwrap();
    std::fs::write(group.join("marker"), b"preserve").unwrap();
    let record = dir.path().join("s.cleanup.json");
    let uid = crate::syscall::geteuid();
    let processes = vec![OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    }];
    let definition = process_definition_sha256(&processes, uid).unwrap();
    write_record(
        &record,
        vec![],
        vec![],
        uid,
        "another-boot".into(),
        definition,
    );
    let mut left: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
    left["cgroup"] = serde_json::json!({ "path": group, "device": 1, "inode": 2 });
    std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();

    let session = CommandSession::new(processes, uid)
        .unwrap()
        .with_record(record.clone());

    assert!(session.is_ok());
    assert!(!record.exists(), "nothing of another boot is still owed");
    assert_eq!(std::fs::read(group.join("marker")).unwrap(), b"preserve");
}
