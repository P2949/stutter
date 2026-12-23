use super::{super::*, support::*};

#[test]
fn active_window_decision_tracks_washout_and_measurement_windows() {
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(live_experiment());

    let mut observation = observation(1_000, 150);
    observation.focus_kind = Some(crate::focus::FocusGroupKind::Game);
    observation.focus_confidence = 0.95;
    observation.primary_situation =
        crate::autotune::situation::SituationKind::GameCpuSchedulerPressure;

    let washout = manager.active_window_decision(&observation).unwrap();
    assert!(matches!(washout, AutotuneDecision::Noop { .. }));
    assert!(decision_reason(&washout).contains("washout window"));

    observation.now_unix_nanos = 250;
    let measurement = manager.active_window_decision(&observation).unwrap();
    assert!(matches!(measurement, AutotuneDecision::Noop { .. }));
    assert!(decision_reason(&measurement).contains("measurement window"));

    assert!({
        observation.now_unix_nanos = 350;
        manager.active_window_decision(&observation).is_none()
    });
}

#[test]
fn unsafe_observation_bypasses_active_window_wait() {
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(live_experiment());

    // A safe observation inside the washout is held (the control): without it every `None` below could come from the
    // default observation's unknown focus instead of the condition under test (W04 A-04/A-05/LX-13).
    let safe = || {
        let mut safe = observation(1_000, 150);
        safe.focus_kind = Some(crate::focus::FocusGroupKind::Game);
        safe.focus_confidence = 0.95;
        safe.primary_situation =
            crate::autotune::situation::SituationKind::GameCpuSchedulerPressure;
        safe
    };
    assert!(matches!(
        manager.active_window_decision(&safe()),
        Some(AutotuneDecision::Noop { .. })
    ));

    let mut disappeared = safe();
    disappeared.target_present = false;
    assert!(manager.active_window_decision(&disappeared).is_none());

    let mut low_quality = safe();
    low_quality.data_quality = crate::autotune::quality::OnlineDataQuality::Low {
        reasons: vec![crate::autotune::quality::QualityReason::new(
            crate::autotune::quality::OnlineDataQualityReasonCode::MeasurementUncertain,
            "stale target sample",
        )],
    };
    assert!(manager.active_window_decision(&low_quality).is_none());

    let mut unhealthy = safe();
    unhealthy.system_health.ok_for_apply = false;
    unhealthy.system_health.reason_code = Some("instrumentation_probe_failed".to_owned());
    assert!(manager.active_window_decision(&unhealthy).is_none());

    // Focus leaving the game ends the wait as well.
    let mut idle = safe();
    idle.focus_kind = Some(crate::focus::FocusGroupKind::Idle);
    assert!(manager.active_window_decision(&idle).is_none());
}

#[test]
fn keep_current_records_kept_state_and_clears_active_experiment() {
    let journal_path = temp_journal_path("keep");
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(live_experiment());
    let mut controller_state = ControllerRuntimeState {
        unsuccessful_trials: Default::default(),
        active_experiment: Some(crate::autotune::controller::ActiveExperiment {
            baseline_signals: Default::default(),
            experiment_id: ExperimentId::new("experiment-active"),
            candidate: low_risk_candidate(),
            baseline_score: score(1_000),
        }),
        ..ControllerRuntimeState::default()
    };
    let mut active_profile_state = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor::default();
    let observation = observation(500, 400);

    let outcome = manager
        .apply_decision_side_effects_with_executor(
            input(journal_path),
            LiveExperimentRuntimeState {
                controller_state: &mut controller_state,
                active_profile_state: &mut active_profile_state,
            },
            &observation,
            &AutotuneDecision::KeepCurrent {
                experiment_id: ExperimentId::new("experiment-active"),
                reason: "candidate improved".to_owned(),
            },
            "candidate improved",
            &mut executor,
        )
        .unwrap();

    assert_eq!(outcome.event, LiveExperimentEvent::Kept);
    assert!(!manager.has_active_experiment());
    assert_eq!(controller_state.phase, ControllerPhase::Cooldown);
    assert!(controller_state.active_experiment.is_none());
    assert_eq!(active_profile_state.kept_action_count(), 1);
    let evidence = outcome
        .history_context
        .as_ref()
        .and_then(|context| context.objective_evidence.as_ref())
        .expect("a kept experiment records the comparison that kept it");
    assert_eq!(evidence.objective, low_risk_candidate().objective());
    assert!(
        evidence.decision.experiment_result()
            != crate::autotune::comparison::ExperimentResult::Invalid {
                reason: String::new()
            }
    );
    assert_eq!(executor.rollback_calls, 0);
    assert_eq!(
        outcome
            .history_context
            .as_ref()
            .map(|context| context.rollback_performed),
        Some(false)
    );
}

#[test]
fn compare_keep_result_rejects_io_candidate_when_live_io_signal_regresses() {
    let experiment = LiveExperiment {
        experiment_id: ExperimentId::new("io-test"),
        safety_class: SafetyClass::ReversibleMediumRisk,
        mode: DaemonMode::ApplyMediumRisk,
        candidate: CandidateAction::IoPrio {
            plan: crate::autotune::planning::executable_plan::IoPrioActionPlan {
                name: "fake-io".to_owned(),
                action: crate::actions::ioprio::IoPrioAction {
                    targets: vec![crate::actions::TaskIdentity {
                        tid: (99999).into(),
                        process_pid: Some((99999).into()),
                        comm: Some("fake-io".to_owned()),
                        starttime_ticks: None,
                    }],
                    ioprio: crate::actions::ioprio::IoPrioValue::best_effort(0),
                    policy: crate::actions::ioprio::IoPrioPolicy {
                        allow_ioprio_changes: true,
                        strong_block_io_evidence: true,
                        ..Default::default()
                    },
                },
                target_root_pid: Some(99999),
                evidence: Vec::new(),
                objective: ObjectiveKind::IoLatency,
            },
        },
        baseline_score: score(1_000),
        baseline_signals: ObjectiveSignals {
            block_io_overlap_count: Some(1),
            block_io_worst_latency_ns: Some(2_000_000),
            ..ObjectiveSignals::from_window_score(&score(1_000))
        },
        baseline_active_config: None,
        applied_unix_nanos: 10,
        washout_until_unix_nanos: 20,
        measure_until_unix_nanos: 30,
        rollback: fake_rollback(),
    };
    let candidate_score = score(800);
    let observation = AutotuneObservation {
        target_present: true,
        target_root_pid: Some(99999),
        data_quality: OnlineDataQuality::High,
        objective_signals: ObjectiveSignals {
            block_io_overlap_count: Some(2),
            block_io_worst_latency_ns: Some(3_000_000),
            ..ObjectiveSignals::from_window_score(&candidate_score)
        },
        ..AutotuneObservation::default()
    };

    let result =
        LiveExperimentManager::compare_keep_result(&experiment, &candidate_score, &observation);

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
    assert_eq!(experiment.candidate.objective(), ObjectiveKind::IoLatency);
}

#[test]
fn a_keep_point_with_no_restore_baseline_faults_and_retains_authority() {
    let journal_path = temp_journal_path("keep-point-regressed");
    let mut manager = LiveExperimentManager::new();
    manager.set_current_for_tests(live_experiment());
    let mut controller_state = ControllerRuntimeState::default();
    let mut active_profile_state = ActiveProfileState::default();
    let mut executor = FakeLiveExecutor::default();
    let observation = observation(1_200, 400);

    let outcome = manager
        .apply_decision_side_effects_with_executor(
            input(journal_path),
            LiveExperimentRuntimeState {
                controller_state: &mut controller_state,
                active_profile_state: &mut active_profile_state,
            },
            &observation,
            &AutotuneDecision::KeepCurrent {
                experiment_id: ExperimentId::new("experiment-active"),
                reason: "candidate looked fine".to_owned(),
            },
            "candidate looked fine",
            &mut executor,
        )
        .unwrap();

    assert_eq!(outcome.event, LiveExperimentEvent::Faulted);
    assert_eq!(executor.rollback_calls, 1);
    assert!(manager.has_active_experiment());
    let evidence = outcome
        .history_context
        .and_then(|context| context.objective_evidence)
        .expect("a revert caused by the keep-point comparison records that comparison");
    assert!(!matches!(
        evidence.decision.experiment_result(),
        crate::autotune::comparison::ExperimentResult::Improved { .. }
    ));
    // The evidence is consumed by the fault it caused.
    assert!(manager.pending_objective_evidence.is_none());
}
