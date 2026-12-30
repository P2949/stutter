use super::{super::*, support::*};
use crate::autotune::{
    kept::KeptCandidateState,
    kept_ledger::{KeptLedgerEntry, kept_ledger_path, read_kept_ledger, record_kept},
};

fn kept_state(name: &str) -> KeptCandidateState {
    let candidate = CandidateAction::fake(
        ActionId::new(name.to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    KeptCandidateState::new(
        ExperimentId::new(format!("experiment-{name}")),
        candidate,
        score(1_000),
        score(500),
        fake_rollback(),
        10,
        "kept",
    )
}

fn ledger_entry(kept: &KeptCandidateState) -> KeptLedgerEntry {
    KeptLedgerEntry {
        boot_id: stutter_core::boot::current_boot_id().ok(),
        experiment_id: kept.experiment_id.clone(),
        action_id: kept.candidate.action_id(),
        candidate: kept.candidate.profile_name().to_owned(),
        rollback_token: kept.rollback.clone(),
        mode: None,
        safety_class: None,
        worker_managed: None,
        worker_plan_json: None,
        kept_unix_nanos: 10,
        restore_acknowledged: false,
    }
}

#[test]
fn medium_risk_journal_metadata_persists_worker_rollback_provenance_and_plan() {
    let journal_path = temp_journal_path("worker-rollback-provenance");
    let mut controller_state = ControllerRuntimeState::default();
    let candidate = validated_medium_risk_candidate(&mut controller_state);
    let input = medium_input(journal_path, None);
    let metadata = super::super::journal::controller_journal_metadata_for_candidate(
        &input,
        &candidate,
        &observation(500, 400),
        Some(1),
        "verified",
    );

    assert_eq!(metadata.worker_managed, Some(true));
    let plan_json = metadata.worker_plan_json.as_deref().unwrap();
    let plan: crate::daemon::privilege::PrivilegedWorkerCandidatePlan =
        serde_json::from_str(plan_json).unwrap();
    let restored_candidate = plan.into_plan_request().unwrap().candidate;
    assert_eq!(restored_candidate.action_id(), candidate.action_id());
}

#[test]
fn keeping_a_worker_mutation_persists_worker_rollback_plan_in_the_ledger() {
    let journal_path = temp_journal_path("worker-kept-rollback-provenance");
    let experiment = nice_live_experiment_with_baseline_config();
    let candidate_id = experiment.candidate.action_id();
    let input = medium_input(journal_path.clone(), None);
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(experiment);
    let mut controller_state = ControllerRuntimeState::default();
    let mut profile = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor::default();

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

    let ledger = read_kept_ledger(&kept_ledger_path(&journal_path)).unwrap();
    let entry = ledger.entries.first().unwrap();
    assert_eq!(entry.worker_managed, Some(true));
    let plan: crate::daemon::privilege::PrivilegedWorkerCandidatePlan =
        serde_json::from_str(entry.worker_plan_json.as_deref().unwrap()).unwrap();
    assert_eq!(
        plan.into_plan_request().unwrap().candidate.action_id(),
        candidate_id
    );
}

#[test]
fn keeping_an_experiment_makes_its_token_durable_before_the_next_experiment() {
    let journal_path = temp_journal_path("kept-ledger");
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(live_experiment());
    let mut controller_state = ControllerRuntimeState::default();
    let mut profile = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor::default();

    manager
        .keep_current_experiment_with_executor(
            &input(journal_path.clone()),
            &mut controller_state,
            &mut profile,
            &observation(500, 400),
            "improved",
            &mut executor,
        )
        .unwrap();

    assert_eq!(profile.kept_action_count(), 1);
    let ledger = read_kept_ledger(&kept_ledger_path(&journal_path)).unwrap();
    assert_eq!(ledger.entries.len(), 1);
    assert_eq!(ledger.entries[0].rollback_token, fake_rollback());
}

#[test]
fn releasing_kept_actions_restores_each_and_retires_its_ledger_entry() {
    let journal_path = temp_journal_path("kept-release");
    let mut profile = ActiveProfileState::default();
    let kept = kept_state("fake-kept");
    record_kept(&kept_ledger_path(&journal_path), ledger_entry(&kept)).unwrap();
    profile
        .record_kept_candidate(
            kept,
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    let mut executor = FakeLiveExecutor::proved_exit();

    let release = LiveExperimentManager::release_kept_actions_with_executor(
        &input(journal_path.clone()),
        &mut profile,
        &observation(500, 400),
        "test",
        &mut executor,
    );

    assert_eq!((release.restored, release.failed), (1, 0));
    assert_eq!(executor.rollback_calls, 1);
    assert_eq!(profile.kept_action_count(), 0);
    assert!(
        read_kept_ledger(&kept_ledger_path(&journal_path))
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn a_release_whose_ledger_entry_cannot_be_retired_is_reported_as_failed() {
    let journal_path = temp_journal_path("kept-retire-fails");
    let mut profile = ActiveProfileState::default();
    let kept = kept_state("fake-kept-retire");
    profile
        .record_kept_candidate(
            kept,
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    // A directory where the ledger file belongs: it can be neither read nor rewritten.
    std::fs::create_dir_all(kept_ledger_path(&journal_path)).unwrap();
    let mut executor = FakeLiveExecutor::proved_exit();

    let release = LiveExperimentManager::release_kept_actions_with_executor(
        &input(journal_path.clone()),
        &mut profile,
        &observation(500, 400),
        "test",
        &mut executor,
    );

    assert_eq!(executor.rollback_calls, 1);
    assert_eq!((release.restored, release.failed), (0, 1));
    // It stays held, so that a later stop cannot succeed while the ledger still carries it.
    assert_eq!(profile.kept_action_count(), 1);
    std::fs::remove_dir_all(kept_ledger_path(&journal_path)).unwrap();
    let again = LiveExperimentManager::release_kept_actions_with_executor(
        &input(journal_path.clone()),
        &mut profile,
        &observation(500, 400),
        "test",
        &mut executor,
    );
    assert_eq!((again.restored, again.failed), (1, 0));
    assert_eq!(profile.kept_action_count(), 0);
}

#[test]
fn a_kept_action_that_cannot_be_restored_stays_kept_and_in_the_ledger() {
    let journal_path = temp_journal_path("kept-release-fails");
    let mut profile = ActiveProfileState::default();
    let kept = kept_state("fake-kept-fails");
    record_kept(&kept_ledger_path(&journal_path), ledger_entry(&kept)).unwrap();
    profile
        .record_kept_candidate(
            kept,
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    let mut executor = FakeLiveExecutor {
        fail_rollback: true,
        ..FakeLiveExecutor::default()
    };

    let release = LiveExperimentManager::release_kept_actions_with_executor(
        &input(journal_path.clone()),
        &mut profile,
        &observation(500, 400),
        "test",
        &mut executor,
    );

    assert_eq!((release.restored, release.failed), (0, 1));
    assert_eq!(profile.kept_action_count(), 1);
    assert_eq!(
        read_kept_ledger(&kept_ledger_path(&journal_path))
            .unwrap()
            .entries
            .len(),
        1
    );
}

#[test]
fn a_cooldown_decision_never_clears_a_fault() {
    let journal_path = temp_journal_path("cooldown-keeps-fault");
    let mut manager = LiveExperimentManager::new();
    let mut controller_state = ControllerRuntimeState {
        unsuccessful_trials: Default::default(),
        phase: ControllerPhase::Faulted,
        ..ControllerRuntimeState::default()
    };
    let mut profile = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor::default();

    manager
        .apply_decision_side_effects_with_executor(
            input(journal_path),
            LiveExperimentRuntimeState {
                controller_state: &mut controller_state,
                active_profile_state: &mut profile,
            },
            &observation(1_000, 400),
            &AutotuneDecision::EnterCooldown {
                duration: std::time::Duration::from_secs(60),
                reason: "cooldown".to_owned(),
            },
            "cooldown",
            &mut executor,
        )
        .unwrap();

    assert_eq!(controller_state.phase, ControllerPhase::Faulted);
    assert!(controller_state.cooldown_until_unix_nanos.is_some());
}

/// The release of a kept action is written to the journal as a verified restore before the journal is cleared, so an
/// experiment's recorded history ends on it.
#[test]
fn releasing_a_kept_action_records_the_verified_restore_in_the_journal() {
    use std::sync::{Arc, Mutex};

    use crate::autotune::controller_journal::{ControllerJournalState, set_journal_tap};
    let _turn = crate::autotune::research::evidence_archive::TAP_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let journal_path = temp_journal_path("kept-release-journal");
    let mut profile = ActiveProfileState::default();
    let kept = kept_state("fake-kept-journal");
    record_kept(&kept_ledger_path(&journal_path), ledger_entry(&kept)).unwrap();
    // The journal as a keep leaves it.
    crate::autotune::controller_journal::write_controller_journal_phase_with_metadata(
        &journal_path,
        ControllerJournalState::Keeping,
        kept.experiment_id.clone(),
        kept.candidate.action_id(),
        Some(kept.rollback.clone()),
        Default::default(),
    )
    .unwrap();
    profile
        .record_kept_candidate(
            kept,
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    let written: Arc<Mutex<Vec<ControllerJournalState>>> = Default::default();
    let seen = written.clone();
    set_journal_tap(Some(Arc::new(move |record| {
        if record
            .experiment_id
            .as_ref()
            .is_some_and(|id| id.as_str() == "experiment-fake-kept-journal")
        {
            seen.lock().unwrap().push(record.state);
        }
    })));
    let release = LiveExperimentManager::release_kept_actions_with_executor(
        &input(journal_path.clone()),
        &mut profile,
        &observation(500, 400),
        "test",
        &mut FakeLiveExecutor::proved_exit(),
    );
    set_journal_tap(None);
    assert_eq!((release.restored, release.failed), (1, 0));
    assert_eq!(*written.lock().unwrap(), [ControllerJournalState::Reverted]);
    let after =
        crate::autotune::controller_journal::read_controller_journal(&journal_path).unwrap();
    assert_eq!(after.state, ControllerJournalState::Clean);
}

#[test]
fn a_kept_release_is_journaled_verified_only_after_a_matching_read_back() {
    let released = |post_rollback: Option<ActiveConfigSnapshot>| {
        let journal_path = temp_journal_path("kept-release-read-back");
        let input = medium_input(journal_path.clone(), None);
        let mut manager = LiveExperimentManager::new();
        manager.set_current_for_tests(nice_live_experiment_with_baseline_config());
        let mut controller_state = ControllerRuntimeState::default();
        let mut profile = ActiveProfileState::default();
        let mut executor = FakeLiveExecutor {
            post_rollback_active_config: post_rollback,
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
        let release = LiveExperimentManager::release_kept_actions_with_executor(
            &input,
            &mut profile,
            &observation(500, 400),
            "test",
            &mut executor,
        );
        // Tried again, as the next tick would.
        LiveExperimentManager::release_kept_actions_with_executor(
            &input,
            &mut profile,
            &observation(500, 400),
            "test",
            &mut executor,
        );
        (
            (release.restored, release.failed),
            profile.kept_action_count(),
            std::fs::read_to_string(input.audit_path.as_ref().unwrap()).unwrap(),
        )
    };

    let (counts, held, audit) = released(Some(active_nice_config(42, 0)));
    assert_eq!((counts, held), ((1, 0), 0));
    assert!(audit.contains("(rollback_verified)"));
    // A52-02: an acknowledged rollback whose read-back differs or is missing restores nothing.
    for read_back in [Some(active_nice_config(42, 5)), None] {
        let (counts, held, audit) = released(read_back);
        assert_eq!((counts, held), ((0, 1), 1));
        assert!(audit.contains("rollback_acknowledged_unverified"));
        assert_eq!(audit.matches("kept action release not proved").count(), 1);
    }
}
