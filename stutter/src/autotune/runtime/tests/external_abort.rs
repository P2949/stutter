use super::*;

#[test]
fn a_trial_aborted_from_outside_is_not_counted_against_the_candidate() {
    let root = crate::test_support::TestRoot::new("external-abort");
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(std::process::id()), None);
    config.history_log = None;
    config.controller_journal_path = Some(root.join("controller.json"));
    config.simulate_action_effects = true;
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::Nice {
        plan: crate::autotune::planning::executable_plan::NiceActionPlan {
            name: "aborted-outside".to_owned(),
            action: crate::actions::nice::NiceAction {
                targets: Vec::new(),
                nice: 5,
                policy: Default::default(),
            },
            target_root_pid: Some(1234),
            evidence: Vec::new(),
            objective: crate::autotune::objective::ObjectiveKind::DesktopInteractivity,
        },
    };
    let mut experiment = fake_live_experiment(candidate);
    experiment.rollback = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    runtime.live_experiments.set_current_for_tests(experiment);
    // The stale observation looks healthy and complete, as the one before a focus change does.
    runtime.last_observation.target_present = true;
    runtime.last_observation.system_health.ok_for_apply = true;
    runtime.last_observation.data_quality = crate::autotune::quality::OnlineDataQuality::High;
    for phase in [
        AutotuneRuntimePhase::ObservingBaseline,
        AutotuneRuntimePhase::Planning,
        AutotuneRuntimePhase::ApplyingCandidate,
        AutotuneRuntimePhase::MeasuringCandidate,
    ] {
        runtime.transition_runtime_phase(phase, "test").unwrap();
    }

    runtime.rollback_on_stop("focus changed").unwrap();

    assert!(!runtime.has_active_experiment());
    assert!(
        runtime.controller.state.unsuccessful_trials.is_empty(),
        "{:?}",
        runtime.controller.state.unsuccessful_trials
    );
}
