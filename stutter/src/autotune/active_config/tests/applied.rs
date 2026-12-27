use std::path::PathBuf;

use super::support::*;
use crate::{
    actions::RollbackToken,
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
