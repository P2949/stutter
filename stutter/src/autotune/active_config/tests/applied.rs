use std::path::PathBuf;

use super::support::*;
use crate::{
    actions::{AppliedAffinity, RollbackToken},
    affinity::{AffinityRecord, CpuMask},
    autotune::{
        active_config::{ActiveConfigMatch, ActiveConfigMatchInput},
        observation::ActiveConfigSnapshot,
        planning::candidate::CandidateAction,
    },
    process_tree::TaskClass,
    profile_restore::{PROFILE_RESTORE_SCHEMA_VERSION, ProfileRestoreState, save_restore_state},
    test_support::TestRoot,
};

const PROCESS: u32 = 11;

fn token(root: &TestRoot, process_pid: Option<u32>) -> RollbackToken {
    let path: PathBuf = root.join("restore.json");
    let state = ProfileRestoreState {
        schema_version: PROFILE_RESTORE_SCHEMA_VERSION,
        affinity_records: vec![AffinityRecord {
            tid: PROCESS.into(),
            process_pid: process_pid.map(Into::into),
            process_starttime_ticks: process_pid.map(|_| 1),
            task_starttime_ticks: None,
            original_mask: CpuMask::parse("0-7").unwrap(),
            applied_mask: CpuMask::parse("0-1").unwrap(),
        }],
        ..ProfileRestoreState::default()
    };
    save_restore_state(&path, &state).unwrap();
    RollbackToken::CpuAffinityRestoreFile {
        path,
        affected_tasks: 1,
        applied: Vec::new(),
    }
}

fn applied_match(rollback: &RollbackToken, snapshot: &ActiveConfigSnapshot) -> ActiveConfigMatch {
    let candidate =
        CandidateAction::cpu_affinity_profile(profile_for_class(TaskClass::Game, "0-1"), PROCESS);
    let mut later = active_task_with_class(22, TaskClass::Game);
    later.process_pid = PROCESS.into();
    let active_tasks = vec![active_task_with_class(PROCESS, TaskClass::Game), later];
    candidate.matches_applied_config(
        rollback,
        ActiveConfigMatchInput {
            snapshot,
            active_tasks: &active_tasks,
        },
    )
}

#[test]
fn a_thread_created_after_the_apply_is_not_external_mutation() {
    let root = TestRoot::new("applied-new-thread");
    let rollback = token(&root, None);
    // Thread 22 keeps the full mask it was born with; only thread 11 was changed.
    let result = applied_match(&rollback, &affinity_snapshot([(11, "0-1"), (22, "0-7")]));
    assert!(result.is_match(), "{result:?}");
}

#[test]
fn a_recorded_thread_whose_mask_changed_differs() {
    let root = TestRoot::new("applied-changed");
    let rollback = token(&root, None);
    let result = applied_match(&rollback, &affinity_snapshot([(11, "0-7"), (22, "0-1")]));
    assert!(result.is_differs(), "{result:?}");
}

#[test]
fn an_unread_recorded_thread_is_unknown_unless_it_has_exited() {
    let root = TestRoot::new("applied-unread");
    let snapshot = affinity_snapshot([(22, "0-7")]);
    let unread = applied_match(&token(&root, None), &snapshot);
    assert!(
        matches!(unread, ActiveConfigMatch::Unknown { .. }),
        "{unread:?}"
    );
    // No process has this PID, so the recorded thread is gone.
    let exited = applied_match(&token(&root, Some(u32::MAX - 1)), &snapshot);
    assert!(exited.is_match(), "{exited:?}");
}

/// The worker's restore file cannot be read by the controller: the token alone must show both drift and its absence.
#[test]
fn a_token_that_carries_what_was_applied_needs_no_restore_file() {
    let rollback = RollbackToken::CpuAffinityRestoreFile {
        path: PathBuf::from("/nonexistent/worker-private/restore.json"),
        affected_tasks: 1,
        applied: vec![AppliedAffinity {
            tid: PROCESS.into(),
            mask: "0-1".to_owned(),
            process_pid: None,
            process_starttime_ticks: None,
            task_starttime_ticks: None,
        }],
    };
    let kept = applied_match(&rollback, &affinity_snapshot([(11, "0-1"), (22, "0-7")]));
    assert!(kept.is_match(), "{kept:?}");
    let changed = applied_match(&rollback, &affinity_snapshot([(11, "0-7"), (22, "0-1")]));
    assert!(changed.is_differs(), "{changed:?}");
}

/// A token written before the masks were recorded must keep its bytes: the worker's ledger compares digests.
#[test]
fn a_token_without_applied_masks_serializes_as_it_did() {
    let old = r#"{"kind":"cpu-affinity-restore-file","restore_path":"/r.json","affected_tasks":2}"#;
    let token: RollbackToken = serde_json::from_str(old).unwrap();
    assert_eq!(serde_json::to_string(&token).unwrap(), old);
}

/// A52-09: the recorded thread's id belongs to a later thread of the same live process. Whatever its mask, it is not
/// the thread that was changed, and it is neither drift nor proof that the action holds.
#[test]
fn a_reused_thread_id_is_not_the_recorded_thread_whatever_its_mask() {
    let process = std::process::id();
    let tasks = std::path::Path::new("/proc")
        .join(process.to_string())
        .join("task");
    let process_start =
        crate::process_tree::process_starttime_at(std::path::Path::new("/proc"), process).unwrap();
    let thread_start = crate::process_tree::process_starttime_at(&tasks, process).unwrap();
    let token = |task_start| RollbackToken::CpuAffinityRestoreFile {
        path: PathBuf::from("/nonexistent/restore.json"),
        affected_tasks: 1,
        applied: vec![AppliedAffinity {
            tid: process.into(),
            mask: "0-1".to_owned(),
            process_pid: Some(process.into()),
            process_starttime_ticks: Some(process_start),
            task_starttime_ticks: Some(task_start),
        }],
    };
    let changed = affinity_snapshot([(process, "0-7"), (22, "0-7")]);
    let same = applied_match(&token(thread_start), &changed);
    assert!(same.is_differs(), "{same:?}");
    let reused = applied_match(&token(thread_start + 1), &changed);
    assert!(!reused.is_differs(), "{reused:?}");
}

/// A planned target records its thread's start time, which is not its process's: a live worker thread with no value
/// read is unknown, not gone.
#[test]
fn a_live_thread_whose_value_cannot_be_read_is_not_taken_for_exited() {
    let (sent, received) = std::sync::mpsc::channel();
    let (release, wait) = std::sync::mpsc::channel::<()>();
    // A later start time than the process's own.
    std::thread::sleep(std::time::Duration::from_millis(50));
    let worker = std::thread::spawn(move || {
        sent.send(crate::syscall::gettid()).unwrap();
        let _ = wait.recv();
    });
    let tid = received.recv().unwrap();
    let process = std::process::id();
    let tasks = std::path::Path::new("/proc")
        .join(process.to_string())
        .join("task");
    let started = crate::process_tree::process_starttime_at(&tasks, tid).unwrap();
    let mut candidate = nice_candidate_for_rollback();
    if let CandidateAction::Nice { plan } = &mut candidate {
        plan.action.targets = vec![crate::actions::TaskIdentity {
            tid: tid.into(),
            process_pid: Some(process.into()),
            comm: None,
            starttime_ticks: Some(started),
        }];
    }
    let result = candidate.matches_active_config(ActiveConfigMatchInput {
        snapshot: &ActiveConfigSnapshot::default(),
        active_tasks: &[],
    });
    assert!(
        matches!(result, ActiveConfigMatch::Unknown { .. }),
        "{result:?}"
    );
    release.send(()).unwrap();
    worker.join().unwrap();
}
