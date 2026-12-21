use std::collections::BTreeMap;

use super::{
    evidence::new_tasks,
    matrix::records_up_to,
    units::{immutable_chain, parse_show},
    *,
};

#[test]
fn systemctl_show_output_is_parsed_into_properties() {
    let text = "ActiveState=active\nSubState=running\nExecStart={ path=/nix/store/abc-stutter ; argv[]=/nix/store/abc-stutter autotune --mode x ; ignore_errors=no }\nUser=\n";
    let properties = parse_show(text);
    assert_eq!(properties["ActiveState"], "active");
    assert_eq!(properties["User"], "");
    assert_eq!(
        exec_start_path(&properties["ExecStart"]).as_deref(),
        Some("/nix/store/abc-stutter")
    );
    assert_eq!(exec_start_path("{ ignore_errors=no }"), None);
}

#[test]
fn process_status_fields_are_read_as_written() {
    let status =
        "Name:\tstutter\nUid:\t1000\t1000\t1000\t1000\nCapEff:\t000000c001000004\nNoNewPrivs:\t1\n";
    assert_eq!(
        status_field(status, "CapEff").as_deref(),
        Some(CONTROLLER_CAPS)
    );
    assert_eq!(status_field(status, "NoNewPrivs").as_deref(), Some("1"));
    assert_eq!(status_field(status, "Missing"), None);
}

#[test]
fn only_unrestored_tokens_are_outstanding() {
    let ledger = r#"[{"restored":true},{"restored":true},{"restored":false},{}]"#;
    assert_eq!(ledger_counts(ledger).unwrap(), (2, 4));
    assert_eq!(ledger_counts("[]").unwrap(), (0, 0));
    assert!(ledger_counts("not json").is_err());
}

#[test]
fn the_pinned_binary_account_and_capabilities_are_all_required() {
    let mut properties = BTreeMap::new();
    properties.insert("ActiveState".to_owned(), "active".to_owned());
    properties.insert("SubState".to_owned(), "running".to_owned());
    properties.insert("User".to_owned(), "someone".to_owned());
    properties.insert(
        "FragmentPath".to_owned(),
        "/run/systemd/transient/x.service".to_owned(),
    );
    properties.insert("MainPID".to_owned(), "0".to_owned());
    let checks = unit_checks(
        "controller",
        &properties,
        &"0".repeat(64),
        "root",
        "0",
        0,
        true,
    );
    let failed: Vec<_> = checks
        .iter()
        .filter(|check| !check.passed)
        .map(|check| check.name.as_str())
        .collect();
    // Transient units, the wrong account and a missing binary or process all fail.
    assert!(failed.contains(&"controller_declared_by_the_host"));
    assert!(failed.contains(&"controller_account"));
    assert!(failed.contains(&"controller_binary_is_immutable"));
    assert!(failed.contains(&"controller_process_identity"));
}

#[test]
fn an_experiment_counts_only_for_the_fixture_and_only_after_it_was_applied() {
    let record = |pid: u64, ticks: u64, decision: &str| json!({"target": {"root_pid": pid, "process_starttime_ticks": ticks}, "decision": {"decision": decision}});
    let mut outcome = Outcome::default();
    // A resolution without an apply, and another workload's apply, prove nothing.
    fold_outcome(
        &mut outcome,
        &[
            record(7, 70, "candidate_kept"),
            record(9, 70, "candidate_applied"),
        ],
        7,
        70,
    );
    assert_eq!(outcome, Outcome::default());
    // Audit 37 section 2: the fixture's pid reused by another process (another start time), or a record with no start
    // time at all, proves nothing either.
    fold_outcome(
        &mut outcome,
        &[
            record(7, 71, "candidate_applied"),
            json!({"target": {"root_pid": 7}, "decision": {"decision": "candidate_applied"}}),
        ],
        7,
        70,
    );
    assert_eq!(outcome, Outcome::default());
    // The start time may come from the controller's focus instead of the target.
    let focused = json!({"target": {"root_pid": 7}, "focus": {"root_starttimes": {"7": 70}}, "decision": {"decision": "candidate_applied"}});
    fold_outcome(
        &mut outcome,
        &[focused, record(7, 70, "candidate_reverted")],
        7,
        70,
    );
    assert!(outcome.applied);
    assert_eq!(outcome.resolution.as_deref(), Some("candidate_reverted"));
}

#[test]
fn a_protected_chain_must_be_root_owned_and_not_writable() {
    // The system root is, and a user's scratch directory is not.
    assert!(immutable_chain(Path::new("/nix/store")).is_ok());
    let scratch = std::env::temp_dir();
    assert!(immutable_chain(&scratch).is_err());
}

#[test]
fn new_records_returns_complete_lines_and_refuses_rotation() {
    let dir = std::env::temp_dir().join(format!("smoke-records-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.jsonl");
    fs::write(&path, "{\"a\":1}\n{\"a\":2}\n{\"a\":").unwrap();
    let mut cursor = Cursor::at_start(&path);
    assert_eq!(new_records(&path, &mut cursor).len(), 2);
    // The partial line is read once it is complete.
    fs::write(&path, "{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n").unwrap();
    assert_eq!(new_records(&path, &mut cursor).len(), 1);
    // Audit 37 section 2: a rotated or replaced file is not followed; the evidence is incomplete instead.
    fs::remove_file(&path).unwrap();
    fs::write(&path, "{\"b\":1}\n{\"b\":2}\n{\"b\":3}\n{\"b\":4}\n").unwrap();
    assert!(new_records(&path, &mut cursor).is_empty());
    assert!(new_records(&path, &mut cursor).is_empty());
    let completeness = evidence::completeness();
    assert!(!completeness.passed);
    assert!(completeness.detail.contains("rotated or replaced"));
    let _ = fs::remove_dir_all(&dir);
}

/// Audit 37 section 2: a task whose placement cannot be read makes the readback incomplete, not shorter.
#[test]
fn an_unreadable_task_is_incomplete_evidence() {
    let root = std::env::temp_dir().join(format!("smoke-tasks-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let task = root.join("7/task");
    let stat = |tid: u32, started: u64| {
        format!("{tid} (a (b) c) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 {started} 0 0 0\n")
    };
    fs::create_dir_all(task.join("7")).unwrap();
    fs::create_dir_all(task.join("8")).unwrap();
    fs::write(task.join("7/status"), "Cpus_allowed_list:\t2\n").unwrap();
    fs::write(task.join("8/status"), "Cpus_allowed_list:\t2\n").unwrap();
    fs::write(task.join("7/stat"), stat(7, 100)).unwrap();
    fs::write(task.join("8/stat"), stat(8, 105)).unwrap();
    let mut read = evidence::allowed_lists_at(&root, 7).unwrap();
    read.sort_by_key(|task| task.tid);
    let task_of = |tid, started| evidence::TaskPlacement {
        tid,
        started,
        allowed: "2".to_owned(),
    };
    assert_eq!(read, vec![task_of(7, 100), task_of(8, 105)]);
    // Listed and still present, but its status is not readable as a file.
    fs::remove_file(task.join("8/status")).unwrap();
    fs::create_dir(task.join("8/status")).unwrap();
    assert_eq!(evidence::allowed_lists_at(&root, 7), None);
    // A status without the field is no placement either.
    fs::remove_dir(task.join("8/status")).unwrap();
    fs::write(task.join("8/status"), "Name:\tx\n").unwrap();
    assert_eq!(evidence::allowed_lists_at(&root, 7), None);
    // A task whose start time cannot be read has no identity.
    fs::write(task.join("8/status"), "Cpus_allowed_list:\t2\n").unwrap();
    fs::write(task.join("8/stat"), "8 (x) S\n").unwrap();
    assert_eq!(evidence::allowed_lists_at(&root, 7), None);
    // A process that is gone has no placement to read.
    assert_eq!(evidence::allowed_lists_at(&root, 9), Some(Vec::new()));
    let _ = fs::remove_dir_all(&root);
}

/// Audit 37 section 2: no mutation case starts from an invalid state: a failed unit or fence check, an unreadable
/// ledger or any outstanding token refuses before the first case.
#[test]
fn no_mutation_case_starts_from_an_invalid_state() {
    let passed = vec![Check::new("controller_running", true, "")];
    assert_eq!(evidence::pre_mutation_refusal(&passed, &Ok((0, 513))), None);
    let refusal = evidence::pre_mutation_refusal(&passed, &Ok((1, 513))).unwrap();
    assert!(refusal.contains("1 of 513"));
    let refusal = evidence::pre_mutation_refusal(
        &passed,
        &Err(anyhow::anyhow!("sudo: a password is required")),
    )
    .unwrap();
    assert!(refusal.contains("cannot be read"));
    let failed = vec![
        Check::new("controller_running", true, ""),
        Check::new("worker_running_executable_is_the_pinned_build", false, ""),
    ];
    let refusal = evidence::pre_mutation_refusal(&failed, &Ok((0, 1))).unwrap();
    assert!(refusal.contains("worker_running_executable_is_the_pinned_build"));
}

/// Audit 37 section 2: the running executable is bound to one process and to the pinned build.
#[test]
fn the_running_executable_must_be_the_configured_pinned_build_of_one_process() {
    use units::{RunningExecutable, running_executable_verdict};
    let pinned = "a".repeat(64);
    let path = "/nix/store/x-stutter";
    let good = RunningExecutable {
        ticks_before: Some(5),
        link: Some(path.to_owned()),
        digest: Some(pinned.clone()),
        ticks_after: Some(5),
    };
    let verdict = |read: &RunningExecutable| {
        running_executable_verdict("controller", &pinned, Some(path), Some(42), read).passed
    };
    assert!(verdict(&good));
    // Another executable mapped, another path, a restart during the read, or nothing readable: refused.
    assert!(!verdict(&RunningExecutable {
        digest: Some("b".repeat(64)),
        ..good.clone()
    }));
    assert!(!verdict(&RunningExecutable {
        link: Some("/nix/store/y-stutter".to_owned()),
        ..good.clone()
    }));
    assert!(!verdict(&RunningExecutable {
        ticks_after: Some(6),
        ..good.clone()
    }));
    assert!(!verdict(&RunningExecutable::default()));
    assert!(!running_executable_verdict("controller", &pinned, Some(path), None, &good).passed);
}

/// Audit 37 section 2: the fence is this run's own: created only where none exists, replaced or lifted only while it
/// is unchanged, and lifted only after settlement.
#[test]
fn the_fence_is_owned_exclusively_and_lifted_only_after_settlement() {
    use fence::{may_release, may_write};
    // Acquisition: only where no fence exists.
    assert!(may_write(None, None).is_ok());
    assert!(may_write(Some("foreign"), None).is_err());
    // Replacement: only our own unchanged fence.
    assert!(may_write(Some("ours"), Some("ours")).is_ok());
    assert!(may_write(Some("theirs"), Some("ours")).is_err());
    assert!(may_write(None, Some("ours")).is_err());
    // Release: our own unchanged fence, once settled; never a foreign one; nothing when we wrote none.
    assert_eq!(may_release(Some("ours"), Some("ours"), true), Ok(true));
    let kept = may_release(Some("ours"), Some("ours"), false).unwrap_err();
    assert!(
        kept.contains("expires on its own") && kept.contains("outstanding token"),
        "{kept}"
    );

    assert!(may_release(Some("theirs"), Some("ours"), true).is_err());
    assert!(may_release(None, Some("ours"), true).is_err());
    assert_eq!(may_release(Some("foreign"), None, true), Ok(false));
    assert_eq!(may_release(None, None, false), Ok(false));
}

/// Audit 37 section 2: a cooldown waited out before the first case must leave the session room for that case.
#[test]
fn a_wait_that_eats_the_session_refuses_the_next_case() {
    use std::time::Duration;
    assert!(matrix::session_time_left(Duration::from_secs(330), 1800, 180).is_ok());
    assert!(matrix::session_time_left(Duration::from_secs(1500), 1800, 180).is_ok());
    assert!(matrix::session_time_left(Duration::from_secs(1600), 1800, 180).is_err());
    assert!(matrix::session_time_left(Duration::from_secs(4000), 1800, 180).is_err());
}

mod matrix_helpers {
    use super::super::matrix::{cpu_percent, stale_temporaries};

    #[test]
    fn cpu_percent_is_ticks_over_the_clock_rate_and_the_window() {
        // 100 ticks at 100 Hz is one second of CPU; over a ten second window that is 10 percent.
        assert!((cpu_percent(100, 100, 10.0) - 10.0).abs() < 1e-9);
        assert_eq!(cpu_percent(0, 100, 30.0), 0.0);
    }

    #[test]
    fn only_temporaries_of_dead_processes_count_as_stale() {
        let dir = std::env::temp_dir().join(format!("smoke-stale-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("candidate-memory.tmp-4294967290"), b"x").unwrap();
        std::fs::write(
            dir.join(format!("candidate-memory.tmp-{}", std::process::id())),
            b"x",
        )
        .unwrap();
        std::fs::write(dir.join("candidate-memory.json"), b"x").unwrap();
        assert_eq!(stale_temporaries(&dir), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

mod cooldown_and_policy_activity {
    use std::time::Duration;

    use super::super::matrix::{
        ACTION_COOLDOWN_SECONDS, cooldown_deadline, is_state_changing, remaining_until,
    };

    const SECOND: u128 = 1_000_000_000;

    #[test]
    fn policy_activity_is_not_a_state_change_but_an_apply_or_a_restore_is() {
        for policy in ["observed", "noop", "cooldown_entered", "Noop", ""] {
            assert!(!is_state_changing(policy), "{policy}");
        }
        for change in [
            "candidate_applied",
            "candidate_started",
            "candidate_kept",
            "candidate_reverted",
            "restored",
        ] {
            assert!(is_state_changing(change), "{change}");
        }
    }

    #[test]
    fn the_remaining_cooldown_runs_to_the_latest_deadline_any_controller_state_holds() {
        let root =
            std::env::temp_dir().join(format!("stutter-smoke-cooldown-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let history = root.join("history.jsonl");
        assert_eq!(cooldown_deadline(&history).unwrap(), None);
        let applied = |at: u128| {
            format!("{{\"unix_nanos\":{at},\"decision\":{{\"decision\":\"candidate_applied\"}}}}\n")
        };
        // A rotated generation still counts, and a line still being written does not damage the current one.
        std::fs::write(root.join("history.jsonl.1"), applied(1_000 * SECOND)).unwrap();
        std::fs::write(
            &history,
            "{\"decision\":{\"decision\":\"observed\"}}\n{\"unix_nan",
        )
        .unwrap();
        let from_application = 1_000 * SECOND + u128::from(ACTION_COOLDOWN_SECONDS) * SECOND;
        assert_eq!(cooldown_deadline(&history).unwrap(), Some(from_application));
        std::fs::write(
            root.join("candidate-memory.json"),
            format!(
                "{{\"entries\":[{{\"cooldown_until_unix_nanos\":{}}}]}}",
                5_000 * SECOND
            ),
        )
        .unwrap();
        assert_eq!(cooldown_deadline(&history).unwrap(), Some(5_000 * SECOND));
        assert_eq!(
            remaining_until(Some(5_000 * SECOND), 4_900 * SECOND),
            Duration::from_secs(100)
        );
        assert_eq!(remaining_until(Some(SECOND), 2 * SECOND), Duration::ZERO);
        assert_eq!(remaining_until(None, SECOND), Duration::ZERO);
        // Damaged state is never read as no cooldown.
        std::fs::write(root.join("daemon_state.json"), "{").unwrap();
        assert!(cooldown_deadline(&history).is_err());
        std::fs::remove_file(root.join("daemon_state.json")).unwrap();
        std::fs::write(&history, "garbage\n").unwrap();
        assert!(cooldown_deadline(&history).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
fn the_workers_socket_is_read_from_its_exec_start_and_only_when_absolute() {
    use super::session::socket_of;
    let property = "{ path=/nix/store/x-stutter ; argv[]=/nix/store/x-stutter privileged-worker --socket /run/stutter-worker-p2949/worker.sock --controller-user p2949 ; ignore_errors=no }";
    assert_eq!(
        socket_of(property),
        Some(std::path::PathBuf::from(
            "/run/stutter-worker-p2949/worker.sock"
        ))
    );
    assert_eq!(
        socket_of("{ path=/x ; argv[]=/x privileged-worker --controller-user p ; }"),
        None
    );
    assert_eq!(
        socket_of("{ path=/x ; argv[]=/x privileged-worker --socket relative.sock ; }"),
        None
    );
    assert_eq!(socket_of(""), None);
}

#[test]
fn the_workers_report_must_be_exactly_the_fence_that_was_written() {
    use stutter::api::daemon::FenceReport;

    use super::session::{Expected, mismatches};
    let report = |state: &str, pid: Option<u32>, ticks: Option<u64>| FenceReport {
        protocol: 1,
        state: state.to_owned(),
        reason: None,
        root_pid: pid,
        start_ticks: ticks,
        uid: 1000,
        boot_id: "boot".to_owned(),
        fence_sha256: Some("abc".to_owned()),
        outstanding_tokens: None,
    };
    let fixture = Expected::Fixture {
        pid: 7,
        start_ticks: 99,
    };
    assert!(
        mismatches(
            &report("deny_all", None, None),
            &Expected::DenyAll,
            "boot\n",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        mismatches(
            &report("active", Some(7), Some(99)),
            &fixture,
            "boot",
            1000,
            "abc"
        )
        .is_empty()
    );
    // Each way the worker can disagree is its own refusal.
    assert!(
        !mismatches(
            &report("absent", None, None),
            &Expected::DenyAll,
            "boot",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("refusing", None, None),
            &fixture,
            "boot",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("active", Some(8), Some(99)),
            &fixture,
            "boot",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("active", Some(7), Some(98)),
            &fixture,
            "boot",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("deny_all", None, None),
            &Expected::DenyAll,
            "other",
            1000,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("deny_all", None, None),
            &Expected::DenyAll,
            "boot",
            1001,
            "abc"
        )
        .is_empty()
    );
    assert!(
        !mismatches(
            &report("deny_all", None, None),
            &Expected::DenyAll,
            "boot",
            1000,
            "different"
        )
        .is_empty()
    );
    let mut stale = report("deny_all", None, None);
    stale.fence_sha256 = None;
    assert!(!mismatches(&stale, &Expected::DenyAll, "boot", 1000, "abc").is_empty());
    stale.protocol = 2;
    assert!(!mismatches(&stale, &Expected::DenyAll, "boot", 1000, "abc").is_empty());
}

fn tasks(items: &[(u32, u64, &str)]) -> Vec<evidence::TaskPlacement> {
    items
        .iter()
        .map(|(tid, started, allowed)| evidence::TaskPlacement {
            tid: *tid,
            started: *started,
            allowed: (*allowed).to_owned(),
        })
        .collect()
}

/// Restoration is judged task by task, by exact identity and incarnation: a task that exits while the controller is
/// down is not a restore or a failure, a reused thread id is another task, and a task that began later proves nothing.
#[test]
fn a_placement_is_restored_when_every_surviving_original_task_is_at_its_original_value() {
    let original = tasks(&[(1, 10, "2"), (2, 11, "2"), (3, 12, "2"), (4, 13, "2")]);
    assert!(evidence::placement_restored(&original, &original.clone()));
    assert!(evidence::placement_restored(
        &original,
        &tasks(&[(1, 10, "2"), (2, 11, "2"), (3, 12, "2")])
    ));
    // A surviving original task still on another list is not restored, whatever the other tasks say.
    assert!(!evidence::placement_restored(
        &original,
        &tasks(&[(1, 10, "2"), (2, 11, "0"), (3, 12, "2")])
    ));
    // A value the multiset would have allowed on the wrong task is still wrong.
    let mixed = tasks(&[(1, 10, "2"), (2, 11, "0-3")]);
    assert!(!evidence::placement_restored(
        &mixed,
        &tasks(&[(1, 10, "0-3"), (2, 11, "2")])
    ));
    // A reused thread id (another start time) is not the original task, so it alone proves nothing.
    assert!(!evidence::placement_restored(
        &original,
        &tasks(&[(1, 99, "2")])
    ));
    // A new task does not hide a surviving task that was not restored, nor stand in for one.
    assert!(!evidence::placement_restored(
        &original,
        &tasks(&[(1, 10, "0"), (9, 50, "2")])
    ));
    assert!(!evidence::placement_restored(
        &original,
        &tasks(&[(9, 50, "2")])
    ));
    assert!(!evidence::placement_restored(&original, &[]));
}

/// A placement counts as changed only when an original task, as the same incarnation, carries another CPU list; a task that
/// exited, a vanished process, a new task or a reused thread id is not a physical change of the original.
#[test]
fn a_placement_is_changed_only_when_an_original_task_carries_another_list() {
    let original = tasks(&[(1, 10, "2"), (2, 11, "2")]);
    assert!(!evidence::placement_changed(&original, &original.clone()));
    assert!(!evidence::placement_changed(
        &original,
        &tasks(&[(1, 10, "2")])
    ));
    assert!(!evidence::placement_changed(&original, &[]));
    assert!(!evidence::placement_changed(
        &original,
        &tasks(&[(7, 40, "0-3")])
    ));
    assert!(!evidence::placement_changed(
        &original,
        &tasks(&[(1, 77, "0-3")])
    ));
    assert!(evidence::placement_changed(
        &original,
        &tasks(&[(1, 10, "2"), (2, 11, "0-3")])
    ));
}

#[test]
fn only_a_token_naming_the_fixture_process_makes_its_transaction_outstanding() {
    let ledger = r#"[
        {"restored":false,"token":{"records":[{"tid":11,"identity":{"tid":11,"process_pid":10}}]}},
        {"restored":true,"token":{"records":[{"tid":21,"identity":{"tid":21,"process_pid":20}}]}},
        {"restored":false,"plan":{"tree_pid":30}}
    ]"#;
    assert_eq!(ledger_outstanding_for(ledger, 10, None).unwrap(), 1);
    assert_eq!(ledger_outstanding_for(ledger, 30, None).unwrap(), 1);
    // restored, a thread id only, and an unrelated process all prove nothing
    assert_eq!(ledger_outstanding_for(ledger, 20, None).unwrap(), 0);
    assert_eq!(ledger_outstanding_for(ledger, 11, None).unwrap(), 0);
    assert_eq!(ledger_outstanding_for(ledger, 99, None).unwrap(), 0);
    assert!(ledger_outstanding_for("not json", 10, None).is_err());
}

#[test]
fn a_recycled_pid_with_another_start_time_is_not_the_fixtures_token() {
    let ledger = r#"[
        {"restored":false,"identity":{"process_pid":10,"process_starttime_ticks":500}},
        {"restored":false,"identity":{"process_pid":10}}
    ]"#;
    // the entry with a different start time is an earlier process that held the pid
    assert_eq!(ledger_outstanding_for(ledger, 10, Some(900)).unwrap(), 1);
    assert_eq!(ledger_outstanding_for(ledger, 10, Some(500)).unwrap(), 2);
    assert_eq!(ledger_outstanding_for(ledger, 10, None).unwrap(), 2);
}

#[test]
fn only_what_was_recorded_before_the_kill_can_show_the_transaction_was_already_over() {
    let reverted = |at: u64| {
        serde_json::json!({
            "unix_nanos": at,
            "target": {"root_pid": 10, "process_starttime_ticks": 500},
            "decision": {"decision": "candidate_reverted"},
        })
    };
    let records = vec![reverted(100), reverted(300)];
    let early = records_up_to(&records, 200);
    assert_eq!(early.len(), 1);
    let mut outcome = Outcome {
        applied: true,
        resolution: None,
    };
    fold_outcome(&mut outcome, &early, 10, 500);
    assert_eq!(outcome.resolution.as_deref(), Some("candidate_reverted"));
    // a recovery revert written after the kill resolves nothing that preceded it
    let mut later = Outcome {
        applied: true,
        resolution: None,
    };
    fold_outcome(&mut later, &records_up_to(&[reverted(300)], 200), 10, 500);
    assert_eq!(later.resolution, None);
}

#[test]
fn tasks_started_since_the_mutation_are_listed_not_judged() {
    let task = |tid, started, allowed: &str| evidence::TaskPlacement {
        tid,
        started,
        allowed: allowed.to_owned(),
    };
    let original = vec![task(1, 10, "0-3"), task(2, 11, "0-3")];
    let after = vec![task(1, 10, "0-3"), task(2, 99, "0-3"), task(5, 50, "4")];
    // a reused thread id (another start time) and a brand-new task are both new; the surviving original is not
    let new = new_tasks(&original, &after);
    assert_eq!(new, vec![task(2, 99, "0-3"), task(5, 50, "4")]);
    assert!(new_tasks(&original, &original).is_empty());
}

#[test]
fn the_start_time_the_worker_really_records_binds_a_token_to_its_process() {
    // as written in the live ledger: the process-level field is empty, the leader thread's start time is set
    let ledger = r#"[
        {"restored":false,"token":{"records":[{"tid":10,"identity":{"tid":10,"process_pid":10,"starttime_ticks":500,"process_starttime_ticks":null}}]}},
        {"restored":false,"token":{"records":[{"tid":11,"identity":{"tid":11,"process_pid":10,"starttime_ticks":777,"process_starttime_ticks":null}}]}}
    ]"#;
    // another process that held pid 10 (leader entry, other start time) is not this fixture token; a non-leader entry has no
    // process start of its own to compare, so it still counts: the guard rejects what it can prove, never more
    assert_eq!(ledger_outstanding_for(ledger, 10, Some(900)).unwrap(), 1);
    // the same process: both entries count
    assert_eq!(ledger_outstanding_for(ledger, 10, Some(500)).unwrap(), 2);
    assert_eq!(ledger_outstanding_for(ledger, 10, None).unwrap(), 2);
}

#[test]
fn a_token_with_one_record_of_another_process_generation_proves_nothing() {
    let ledger = r#"[{"restored":false,"token":{"records":[
        {"identity":{"tid":10,"process_pid":10,"starttime_ticks":900}},
        {"identity":{"tid":10,"process_pid":10,"starttime_ticks":500}}
    ]}}]"#;
    assert_eq!(ledger_outstanding_for(ledger, 10, Some(900)).unwrap(), 0);
}

#[test]
fn a_complete_history_line_that_is_not_a_record_makes_the_evidence_incomplete() {
    let dir = std::env::temp_dir().join(format!("smoke-malformed-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("history.jsonl");
    // Blank lines and an unfinished tail are not parse failures.
    fs::write(&path, "{\"a\":1}\n\n{\"a\":").unwrap();
    let mut cursor = Cursor::at_start(&path);
    assert_eq!(new_records(&path, &mut cursor).len(), 1);
    assert!(!evidence::completeness().detail.contains("malformed"));
    // A finished line that does not parse is kept out of the records and reported.
    fs::write(&path, "{\"a\":1}\n\n{\"a\":2 oops}\n{\"a\":3}\n").unwrap();
    assert_eq!(new_records(&path, &mut cursor).len(), 1);
    let completeness = evidence::completeness();
    assert!(!completeness.passed);
    assert!(
        completeness.detail.contains("1 malformed record(s)"),
        "{}",
        completeness.detail
    );
    let _ = fs::remove_dir_all(&dir);
}
