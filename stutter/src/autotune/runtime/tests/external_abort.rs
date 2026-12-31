use super::*;
use crate::autotune::objective::ObjectiveKind;

#[test]
fn a_trial_aborted_from_outside_is_not_counted_against_the_candidate() {
    let mut runtime = measuring_runtime("external-abort", ObjectiveKind::DesktopInteractivity);

    runtime.rollback_on_stop("focus changed").unwrap();

    assert!(!runtime.has_active_experiment());
    assert!(
        runtime.controller.state.unsuccessful_trials.is_empty(),
        "{:?}",
        runtime.controller.state.unsuccessful_trials
    );
}

#[test]
fn a_revert_for_a_focus_change_or_an_outside_edit_is_not_counted_either() {
    for reason in [
        "focus policy blocks active experiment: another window",
        "external_mutation_detected: active experiment drifted",
    ] {
        let mut runtime = measuring_runtime("decision-abort", ObjectiveKind::DesktopInteractivity);
        let observation = runtime.last_observation.clone();
        let decision = AutotuneDecision::Revert {
            experiment_id: runtime.live_experiments.current_experiment_id().unwrap(),
            reason: reason.to_owned(),
        };
        runtime
            .apply_decision_side_effects(&observation, &decision, reason)
            .unwrap();
        assert!(
            runtime.controller.state.unsuccessful_trials.is_empty(),
            "{reason}"
        );
    }
}

#[test]
fn a_frame_pacing_trial_without_frames_is_not_counted_against_the_candidate() {
    let counted = |objective| {
        let mut runtime = measuring_runtime("frameless-trial", objective);
        let observation = runtime.last_observation.clone();
        let decision = AutotuneDecision::Revert {
            experiment_id: runtime.live_experiments.current_experiment_id().unwrap(),
            reason: "not improved".to_owned(),
        };
        runtime
            .apply_decision_side_effects(&observation, &decision, "not improved")
            .unwrap();
        !runtime.controller.state.unsuccessful_trials.is_empty()
    };

    assert!(!counted(ObjectiveKind::GameFramePacing));
    assert!(counted(ObjectiveKind::DesktopInteractivity));
}

#[test]
fn a_frame_pacing_trial_requires_frames_in_its_window() {
    let required = |objective| {
        measuring_runtime("frames-required", objective)
            .window_quality_policy()
            .frame_data_policy
            .requires_frames()
    };

    assert!(required(ObjectiveKind::GameFramePacing));
    assert!(!required(ObjectiveKind::DesktopInteractivity));
}

fn measuring_runtime(name: &str, objective: ObjectiveKind) -> AutotuneRuntime {
    let root = crate::test_support::TestRoot::new(name);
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
            objective,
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
    runtime
}
