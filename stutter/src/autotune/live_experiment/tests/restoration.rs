//! A52-02: a rollback that was acknowledged is restored only once that is proved, and a single-use token is not sent
//! twice.
use super::{super::*, support::*};
use crate::autotune::{
    controller::ControllerRuntimeState,
    kept::ActiveProfileState,
    kept_ledger::{kept_ledger_path, read_kept_ledger},
};

/// One kept action released `releases` times against a read-back that differs until the last one.
fn released_until_read_back(
    input: LiveExperimentManagerInput<'_>,
    releases: usize,
) -> (Vec<(usize, usize)>, usize, bool) {
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(nice_live_experiment_with_baseline_config());
    let mut controller_state = ControllerRuntimeState::default();
    let mut profile = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor {
        post_rollback_active_config: Some(active_nice_config(42, 5)),
        ..Default::default()
    };
    manager
        .keep_current_experiment_with_executor(
            &input,
            &mut controller_state,
            &mut profile,
            &observation(500, 400),
            "kept",
            &mut executor,
        )
        .unwrap();
    let ledger = kept_ledger_path(input.controller_journal_path.as_ref().unwrap());
    let counts = (1..=releases)
        .map(|release| {
            if release == releases {
                executor.post_rollback_active_config = Some(active_nice_config(42, 0));
            } else {
                assert!(
                    release == 1
                        || read_kept_ledger(&ledger).unwrap().entries[0].restore_acknowledged
                );
            }
            let done = LiveExperimentManager::release_kept_actions_with_executor(
                &input,
                &mut profile,
                &observation(500, 400),
                "test",
                &mut executor,
            );
            (done.restored, done.failed)
        })
        .collect();
    let retired = read_kept_ledger(&ledger).unwrap().entries.is_empty();
    (counts, executor.rollback_calls, retired)
}

#[test]
fn an_unproved_kept_release_is_read_again_and_a_worker_token_is_not_sent_again() {
    let worker = medium_input(temp_journal_path("unproved-worker"), None);
    assert_eq!(
        released_until_read_back(worker, 3),
        (vec![(0, 1), (0, 1), (1, 0)], 1, true)
    );
    let mut local = input(temp_journal_path("unproved-local"));
    local.audit_path = Some(temp_journal_path("unproved-local-audit"));
    assert_eq!(
        released_until_read_back(local, 3),
        (vec![(0, 1), (0, 1), (1, 0)], 3, true),
        "a local restore is idempotent and is repeated"
    );
}

#[test]
fn an_unproved_experiment_rollback_stays_current_and_a_worker_token_is_not_sent_again() {
    let input = medium_input(temp_journal_path("unproved-experiment"), None);
    let ledger = kept_ledger_path(input.controller_journal_path.as_ref().unwrap());
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(nice_live_experiment_with_baseline_config());
    let mut controller_state = ControllerRuntimeState::default();
    let mut executor = FakeLiveExecutor::default();
    let mut gone = observation(1_000, 400);
    // The window scoring nothing is no proof that the process ended.
    gone.target_present = false;
    let mut roll_back = |manager: &mut LiveExperimentManager, executor: &mut FakeLiveExecutor| {
        manager
            .rollback_active_experiment_with_executor(
                &input,
                &mut controller_state,
                &gone,
                1_000,
                "test",
                executor,
            )
            .unwrap();
        (manager.current.is_some(), executor.rollback_calls)
    };
    assert_eq!(roll_back(&mut manager, &mut executor), (true, 1));
    assert!(read_kept_ledger(&ledger).unwrap().entries[0].restore_acknowledged);
    assert_eq!(roll_back(&mut manager, &mut executor), (true, 1));
    executor.exits.all = true;
    assert_eq!(
        roll_back(&mut manager, &mut executor),
        (true, 1),
        "the threads are gone but not their process"
    );
    executor.exits.nothing_left = true;
    assert_eq!(roll_back(&mut manager, &mut executor), (false, 1));
    assert!(read_kept_ledger(&ledger).unwrap().entries.is_empty());
}

#[test]
fn a_met_obligation_that_cannot_leave_the_ledger_keeps_the_experiment_current() {
    let input = medium_input(temp_journal_path("unretired"), None);
    let ledger = kept_ledger_path(input.controller_journal_path.as_ref().unwrap());
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(nice_live_experiment_with_baseline_config());
    let mut controller_state = ControllerRuntimeState::default();
    let mut executor = FakeLiveExecutor::default();
    let mut gone = observation(1_000, 400);
    gone.target_present = false;
    let mut roll_back = |manager: &mut LiveExperimentManager, executor: &mut FakeLiveExecutor| {
        manager
            .rollback_active_experiment_with_executor(
                &input,
                &mut controller_state,
                &gone,
                1_000,
                "test",
                executor,
            )
            .map(|_| manager.current.is_some())
    };
    assert!(roll_back(&mut manager, &mut executor).unwrap());
    let recorded = std::fs::read(&ledger).unwrap();
    std::fs::write(&ledger, b"not a ledger").unwrap();
    executor.exits.all = true;
    executor.exits.nothing_left = true;
    assert!(roll_back(&mut manager, &mut executor).is_err());
    assert!(manager.current.is_some());
    std::fs::write(&ledger, recorded).unwrap();
    assert!(!roll_back(&mut manager, &mut executor).unwrap());
    assert!(read_kept_ledger(&ledger).unwrap().entries.is_empty());
}
