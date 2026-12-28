use super::*;

#[test]
fn runtime_preserves_selected_focus_membership_and_configured_root_precedence() {
    for (configured_root, expected_samples) in [(None, 2_000), (Some(42), 1_000)] {
        let mut config = AutotuneRuntimeConfig::observe(None, configured_root, None);
        config.history_log = None;
        let mut runtime = AutotuneRuntime::new(config);
        let focus_event = runtime
            .on_event(MonitorEvent::FocusChanged {
                elapsed_ms: 0,
                old_kind: None,
                new_kind: FocusGroupKind::Game,
                root_starttimes: Default::default(),
                root_pids: vec![99],
                member_pids: vec![42, 99],
                confidence: 0.95,
                score: 1.0,
                situation: crate::autotune::state::SituationKind::GameCpuSchedulerPressure,
                reasons: Vec::new(),
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            focus_event.target_root_pid,
            Some(configured_root.unwrap_or(99))
        );
        for pid in [42, 99] {
            runtime.target_state.active_tasks.insert(
                pid.into(),
                crate::process_tree::TaskInfo {
                    tid: pid.into(),
                    process_pid: pid.into(),
                    process_ppid: 1.into(),
                    comm: "game".to_owned(),
                    process_comm: "game".to_owned(),
                    process_starttime_ticks: Some(100),
                    task_starttime_ticks: Some(100),
                    exe_dev: None,
                    exe_ino: None,
                    class: TaskClass::Game,
                    sched_policy: None,
                    from_cgroup: false,
                },
            );
            let mut histogram = crate::metrics::LatencyHistogram::new();
            for _ in 0..1_000 {
                histogram.record(1_000_000);
            }
            runtime.controller.window.push_interval(IntervalRecord {
                elapsed_ms: 1_000,
                task: pid,
                process_pid: Some(pid),
                process_start_ticks: Some(100),
                class: TaskClass::Game,
                samples: 1_000,
                max_ns: 1_000_000,
                histogram: histogram.snapshot(),
                ..IntervalRecord::default()
            });
        }
        let observation = runtime.build_observation();
        assert_eq!(
            observation.objective_signals.runnable_samples,
            Some(expected_samples)
        );
    }
}

#[test]
fn runtime_starts_with_default_observation() {
    let runtime = runtime();
    let observation = runtime.observation();

    assert!(!observation.target_present);
    assert_eq!(observation.target_root_pid, None);
    assert_eq!(observation.score.total, 0);
    assert!(observation.data_quality.blocks_action());
}

#[test]
fn apply_medium_runtime_can_start_reversible_medium_experiment_in_simulation() {
    let daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    let mut daemon_config = daemon_config;
    daemon_config.autotune.allow_medium_risk_apply = true;
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None)
        .with_simulated_action_effects();
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);
    let observation = high_quality_game_observation_with_focus_confidence(0.95);
    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-medium".to_owned()),
        SafetyClass::ReversibleMediumRisk,
    );

    runtime
        .apply_decision_side_effects(
            &observation,
            &AutotuneDecision::StartExperiment {
                candidate,
                reason: "test medium start".to_owned(),
            },
            "test medium start",
        )
        .unwrap();

    assert!(runtime.has_active_experiment());
    assert_eq!(runtime.controller.state.phase, ControllerPhase::Measuring);
    assert_eq!(
        runtime
            .pending_history_context
            .as_ref()
            .map(|context| context.action_kind.as_str()),
        Some("fake")
    );
}

#[test]
fn controller_session_finish_rolls_back_active_experiment_on_clean_stop() {
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(1234), None)
        .with_simulated_action_effects();
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);
    let observation = high_quality_game_observation_with_focus_confidence(0.95);
    runtime.last_observation = observation.clone();

    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-low-risk-stop".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );

    runtime
        .apply_decision_side_effects(
            &observation,
            &AutotuneDecision::StartExperiment {
                candidate,
                reason: "test start".to_owned(),
            },
            "test start",
        )
        .unwrap();

    assert!(runtime.has_active_experiment());

    let exit = super::super::session::settle_before_worker_shutdown(
        &mut runtime,
        Ok("stop requested".to_owned()),
        |runtime| {
            assert!(!runtime.has_active_experiment());
            Ok(())
        },
    )
    .unwrap();

    assert_eq!(exit.reason, "stop requested");
    assert!(!runtime.has_active_experiment());
    assert_eq!(runtime.controller.state.phase, ControllerPhase::Cooldown);
    assert!(runtime.controller.state.active_experiment.is_none());
}

fn simulated_runtime_with_active_experiment() -> AutotuneRuntime {
    let mut config =
        AutotuneRuntimeConfig::observe(None, Some(1234), None).with_simulated_action_effects();
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);
    runtime.prepare_runtime_phase_for_apply_candidate().unwrap();
    runtime
        .transition_runtime_phase(AutotuneRuntimePhase::ApplyingCandidate, "test")
        .unwrap();
    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(CandidateAction::fake(
            crate::actions::ActionId::new("suspend-candidate".to_owned()),
            SafetyClass::ReversibleLowRisk,
        )));
    runtime
        .controller
        .window
        .push_intervals([crate::recorder::IntervalRecord {
            samples: 10,
            ..Default::default()
        }]);
    runtime
}

#[test]
fn suspend_gap_invalidates_window_reverts_candidate_and_stabilizes() {
    use crate::daemon::lifecycle::{DaemonLifecycleAction, LifecycleClockSample};
    let mut runtime = simulated_runtime_with_active_experiment();
    assert_eq!(runtime.controller.window.interval_count(), 1);
    let sample = |boottime_ms, monotonic_ms| LifecycleClockSample {
        boottime_ms,
        monotonic_ms,
    };
    assert!(
        runtime
            .observe_lifecycle_clock(sample(1_000_000, 1_000))
            .unwrap()
            .is_none()
    );
    // BOOTTIME advanced 60 s while MONOTONIC advanced 1 s: suspended.
    let event = runtime
        .observe_lifecycle_clock(sample(1_060_000, 2_000))
        .unwrap()
        .expect("resume must be detected");
    assert!(matches!(
        event,
        crate::daemon::lifecycle::DaemonLifecycleEvent::ResumeDetected { slept_ms: 59_000 }
    ));
    assert_eq!(runtime.controller.window.interval_count(), 0);
    assert!(!runtime.live_experiments.has_active_experiment());
    let transition = runtime.lifecycle.last_transition.as_ref().unwrap();
    assert!(matches!(
        transition.event,
        crate::daemon::lifecycle::DaemonLifecycleEvent::ResumeDetected { .. }
    ));
    assert!(
        transition
            .actions
            .contains(&DaemonLifecycleAction::ClearMeasurementWindows)
    );
    assert!(transition.stabilization_ms.is_some());
    let cooldown = runtime.controller.state.cooldown_until_unix_nanos.unwrap();
    assert!(cooldown > crate::audit::unix_nanos_now());
}

#[test]
fn clock_jitter_below_threshold_does_not_touch_measurements_or_candidate() {
    use crate::daemon::lifecycle::LifecycleClockSample;
    let mut runtime = simulated_runtime_with_active_experiment();
    for (boottime_ms, monotonic_ms) in [(1_000_000, 1_000), (1_004_000, 2_000), (1_005_500, 3_000)]
    {
        assert!(
            runtime
                .observe_lifecycle_clock(LifecycleClockSample {
                    boottime_ms,
                    monotonic_ms,
                })
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(runtime.controller.window.interval_count(), 1);
    assert!(runtime.live_experiments.has_active_experiment());
}

#[test]
fn stopping_the_controller_rolls_back_kept_actions_too() {
    use crate::autotune::kept::KeptCandidateState;
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(1234), None)
        .with_simulated_action_effects();
    let history = tempfile::tempdir().unwrap();
    let history_log = history.path().join("history.jsonl");
    config.history_log = Some(history_log.clone());
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-kept-on-stop".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let window = fake_live_experiment(candidate.clone()).baseline_score;
    runtime
        .controller
        .active_profile_state
        .record_kept_candidate(
            KeptCandidateState::new(
                ExperimentId::new("kept-on-stop"),
                candidate,
                window.clone(),
                window,
                RollbackToken::NiceRestore {
                    records: Vec::new(),
                },
                1,
                "kept",
            ),
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    assert!(runtime.has_kept_actions());
    assert_eq!(runtime.daemon_state_snapshot().held_actions.len(), 1);

    super::super::session::settle_before_worker_shutdown(
        &mut runtime,
        Ok("stop requested".to_owned()),
        |runtime| {
            assert!(!runtime.has_kept_actions());
            assert!(runtime.daemon_state_snapshot().held_actions.is_empty());
            Ok(())
        },
    )
    .unwrap();

    assert!(!runtime.has_kept_actions());
    let written = std::fs::read_to_string(&history_log).unwrap();
    assert!(
        written.contains("\"reason\":\"released: ")
            && written.contains("\"experiment_id\":\"kept-on-stop\"")
            && written.contains("\"rollback_performed\":true"),
        "a released action is recorded as released: {written}"
    );
}

#[test]
fn stop_reports_active_and_kept_restore_failures_together() {
    use crate::autotune::kept::KeptCandidateState;
    let socket = std::env::temp_dir().join(format!(
        "stutter-missing-worker-{}-{}",
        std::process::id(),
        crate::audit::unix_nanos_now()
    ));
    let mut daemon_config = crate::autotune::runtime::daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::Test,
        Some(1234),
        None,
    );
    daemon_config.autotune.worker_only_mutation = true;
    daemon_config.autotune.privileged_worker_socket = Some(socket);
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);
    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(CandidateAction::fake(
            crate::actions::ActionId::new("active-rollback-failure".to_owned()),
            SafetyClass::ReversibleLowRisk,
        )));
    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("kept-rollback-failure".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let window = runtime
        .live_experiments
        .current_experiment()
        .unwrap()
        .baseline_score
        .clone();
    runtime
        .controller
        .active_profile_state
        .record_kept_candidate(
            KeptCandidateState::new(
                ExperimentId::new("kept-rollback-failure"),
                candidate,
                window.clone(),
                window,
                RollbackToken::NiceRestore {
                    records: Vec::new(),
                },
                1,
                "kept rollback failure fixture",
            ),
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 5.0,
            },
        )
        .unwrap();

    let error = runtime
        .rollback_on_stop("aggregate failure test")
        .unwrap_err();

    assert!(
        error
            .to_string()
            .contains("active experiment rollback failed")
    );
    assert!(
        error
            .to_string()
            .contains("kept action(s) remain recoverable")
    );
    assert!(runtime.has_active_experiment());
    assert!(runtime.has_kept_actions());
}

#[test]
fn controller_and_worker_shutdown_errors_are_both_retained() {
    let mut runtime = runtime();
    let result = super::super::session::settle_before_worker_shutdown(
        &mut runtime,
        Err(anyhow::anyhow!("monitor failed")),
        |_| Err(anyhow::anyhow!("worker shutdown failed")),
    );
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains("monitor failed"));
    assert!(error.contains("worker shutdown failed"));
}

#[test]
fn a_firing_memory_guard_restores_a_running_experiment_and_a_quiet_one_leaves_it_alone() {
    use crate::autotune::{
        objective::ObjectiveSignalQuality,
        sensors::{SensorReading, SensorScope},
    };
    let guard = |kills: f64| SensorReading {
        sensor: "oom_guard".to_owned(),
        monotonic_ns: 0,
        scope: SensorScope::Cgroup,
        quality: ObjectiveSignalQuality::Direct,
        values: [
            ("low_delta".to_owned(), 0.0),
            ("high_delta".to_owned(), 0.0),
            ("max_delta".to_owned(), 0.0),
            ("oom_delta".to_owned(), 0.0),
            ("oom_kill_delta".to_owned(), kills),
        ]
        .into_iter()
        .collect(),
        lost: 0,
        provenance: String::new(),
    };
    let mut runtime = simulated_runtime_with_active_experiment();
    // Ticks are evaluated while measuring, which is where a revert is a legal transition.
    runtime
        .transition_runtime_phase(AutotuneRuntimePhase::MeasuringCandidate, "test")
        .unwrap();
    assert!(runtime.has_active_experiment());
    assert!(
        !runtime.abort_on_memory_guard(&[guard(0.0)]).unwrap(),
        "quiet: nothing happens"
    );
    assert!(runtime.has_active_experiment());
    assert!(
        !runtime.abort_on_memory_guard(&[]).unwrap(),
        "no reading: nothing happens"
    );
    assert!(
        runtime.abort_on_memory_guard(&[guard(1.0)]).unwrap(),
        "a kill aborts it"
    );
    assert!(!runtime.has_active_experiment());
    // With nothing running, a firing guard still blocks a new candidate this tick.
    assert!(runtime.abort_on_memory_guard(&[guard(5.0)]).unwrap());
}

#[test]
fn unknown_owner_state_restores_and_unrelated_owners_leave_an_experiment_alone() {
    use crate::integrations::{Daemon, KnownOwner, OwnerReport, SchedExt};
    let mut daemons = std::collections::BTreeMap::new();
    for (owner, _) in crate::integrations::owner_domains() {
        daemons.insert(owner, Daemon::NotRunning);
    }
    let quiet = OwnerReport {
        sched_ext: SchedExt::Disabled,
        daemons: daemons.clone(),
    };
    daemons.insert(KnownOwner::GameMode, Daemon::Running);
    let busy = OwnerReport {
        sched_ext: SchedExt::Disabled,
        daemons,
    };
    let mut runtime = simulated_runtime_with_active_experiment();
    runtime
        .transition_runtime_phase(AutotuneRuntimePhase::MeasuringCandidate, "test")
        .unwrap();
    assert!(runtime.abort_on_owner_appearance(None).unwrap());
    assert!(!runtime.has_active_experiment());
    assert!(!runtime.abort_on_owner_appearance(Some(&quiet)).unwrap());
    // The simulated experiment is an unclassified fake: its operation changes no claimable domain,
    // so GameMode appearing does not touch it, and the claims are remembered.
    assert!(!runtime.abort_on_owner_appearance(Some(&busy)).unwrap());

    let mut runtime = simulated_runtime_with_active_experiment();
    runtime
        .transition_runtime_phase(AutotuneRuntimePhase::MeasuringCandidate, "test")
        .unwrap();
    assert!(!runtime.abort_on_owner_appearance(Some(&quiet)).unwrap());
    assert!(!runtime.abort_on_owner_appearance(Some(&busy)).unwrap());
    assert!(runtime.has_active_experiment());
}

/// D-05: GameMode (task priority) arriving while a Nice experiment measures is a claim on the very domain the
/// experiment changes, so it is restored at once; the same arrival leaves an affinity-free fake alone (shown above).
#[test]
fn an_owner_arriving_for_the_domain_a_real_candidate_changes_restores_it() {
    use crate::{
        actions::{
            TaskIdentity,
            nice::{NiceAction, NicePolicy},
        },
        autotune::{
            objective::ObjectiveKind,
            planning::{
                candidate::{CandidateAction, CandidateEvidence},
                executable_plan::NiceActionPlan,
            },
        },
        integrations::{Daemon, KnownOwner, OwnerReport, SchedExt},
    };
    let candidate = CandidateAction::Nice {
        plan: NiceActionPlan {
            name: "nice-owner-arrival".to_owned(),
            action: NiceAction {
                targets: vec![TaskIdentity {
                    tid: (1234).into(),
                    process_pid: Some((1234).into()),
                    comm: Some("game".to_owned()),
                    starttime_ticks: Some(77),
                }],
                nice: 5,
                policy: NicePolicy::default(),
            },
            target_root_pid: Some(1234),
            evidence: vec![CandidateEvidence::new("cpu_pressure", "high", 0.9)],
            objective: ObjectiveKind::DesktopInteractivity,
        },
    };
    let mut daemons = std::collections::BTreeMap::new();
    for (owner, _) in crate::integrations::owner_domains() {
        daemons.insert(owner, Daemon::NotRunning);
    }
    let quiet = OwnerReport {
        sched_ext: SchedExt::Disabled,
        daemons: daemons.clone(),
    };
    daemons.insert(KnownOwner::GameMode, Daemon::Running);
    let busy = OwnerReport {
        sched_ext: SchedExt::Disabled,
        daemons,
    };
    let mut runtime = simulated_runtime_with_active_experiment();
    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(candidate));
    runtime
        .transition_runtime_phase(AutotuneRuntimePhase::MeasuringCandidate, "test")
        .unwrap();
    assert!(!runtime.abort_on_owner_appearance(Some(&quiet)).unwrap());
    assert!(runtime.has_active_experiment());
    assert!(runtime.abort_on_owner_appearance(Some(&busy)).unwrap());
    assert!(!runtime.has_active_experiment());
}

/// A candidate that was running when the machine suspended has no measurement to keep it
/// on after resume: nothing is recorded as kept and the window starts empty.
#[test]
fn a_candidate_running_across_a_suspend_is_never_recorded_as_kept() {
    use crate::daemon::lifecycle::LifecycleClockSample;
    let mut runtime = simulated_runtime_with_active_experiment();
    for (boottime_ms, monotonic_ms) in [(1_000_000, 1_000), (1_060_000, 2_000)] {
        runtime
            .observe_lifecycle_clock(LifecycleClockSample {
                boottime_ms,
                monotonic_ms,
            })
            .unwrap();
    }
    assert!(!runtime.has_kept_actions());
    assert!(!runtime.live_experiments.has_active_experiment());
    assert_eq!(runtime.controller.window.interval_count(), 0);
}

/// A diagnosis belongs to the measurement window: once the window has moved past it, or has
/// been cleared, it no longer describes the system.
#[test]
fn an_old_or_cleared_diagnosis_no_longer_shapes_the_observation() {
    let mut runtime = simulated_runtime_with_active_experiment();
    let diagnosis = |elapsed_ms| crate::diagnosis::LiveDiagnosisEntry {
        attributed: Default::default(),
        elapsed_ms,
        cause: crate::diagnosis::StutterCause::Unknown,
        confidence: crate::diagnosis::Confidence::High,
        anchor_class: crate::process_tree::TaskClass::Game,
        anchor_comm: "gone".to_owned(),
        evidence: Vec::new(),
    };
    runtime.controller.window.push_diagnosis(diagnosis(1_000));
    assert_eq!(runtime.recent_diagnoses().len(), 1);
    // Intervals keep arriving with no target at all.
    runtime.controller.window.push_interval_loss(3_600_000, 0);
    assert!(runtime.recent_diagnoses().is_empty());

    runtime
        .controller
        .window
        .push_diagnosis(diagnosis(3_600_000));
    assert_eq!(runtime.recent_diagnoses().len(), 1);
    runtime.clear_measurement_window();
    assert!(runtime.recent_diagnoses().is_empty());

    for offset in 0..40 {
        runtime
            .controller
            .window
            .push_diagnosis(diagnosis(3_600_000 + offset));
    }
    assert_eq!(
        runtime.recent_diagnoses().len(),
        crate::autotune::runtime::DEFAULT_RECENT_DIAGNOSIS_LIMIT
    );
}

/// A kept action is not being measured, so a suspend leaves it in place; what must survive is
/// the authority to restore it, and a later stop uses it.
#[test]
fn a_kept_action_stays_restorable_across_a_suspend_and_is_released_on_stop() {
    use crate::{autotune::kept::KeptCandidateState, daemon::lifecycle::LifecycleClockSample};
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(1234), None)
        .with_simulated_action_effects();
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-kept-across-suspend".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let window = fake_live_experiment(candidate.clone()).baseline_score;
    runtime
        .controller
        .active_profile_state
        .record_kept_candidate(
            KeptCandidateState::new(
                ExperimentId::new("kept-across-suspend"),
                candidate,
                window.clone(),
                window,
                RollbackToken::NiceRestore {
                    records: Vec::new(),
                },
                1,
                "kept",
            ),
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
    for (boottime_ms, monotonic_ms) in [(1_000_000, 1_000), (1_060_000, 2_000)] {
        runtime
            .observe_lifecycle_clock(LifecycleClockSample {
                boottime_ms,
                monotonic_ms,
            })
            .unwrap();
    }
    assert!(runtime.has_kept_actions(), "the restore authority was lost");

    super::super::session::settle_before_worker_shutdown(
        &mut runtime,
        Ok("stop requested".to_owned()),
        |runtime| {
            assert!(!runtime.has_kept_actions());
            Ok(())
        },
    )
    .unwrap();
}

#[test]
fn a_stop_whose_rollback_cannot_be_verified_does_not_report_success() {
    let root = crate::test_support::TestRoot::new("stop-unverified-rollback");
    // A live workload: a restore for one that has exited has nothing left to verify.
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(std::process::id()), None);
    config.history_log = None;
    config.controller_journal_path = Some(root.join("controller.json"));
    config.simulate_action_effects = false;
    let mut runtime = AutotuneRuntime::new(config);
    // Nothing to restore and no apply-time baseline: the restore runs, and nothing can show that it restored.
    let candidate = CandidateAction::Nice {
        plan: crate::autotune::planning::executable_plan::NiceActionPlan {
            name: "unverified-rollback".to_owned(),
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
    runtime.last_observation.target_present = true;
    for phase in [
        AutotuneRuntimePhase::ObservingBaseline,
        AutotuneRuntimePhase::Planning,
        AutotuneRuntimePhase::ApplyingCandidate,
        AutotuneRuntimePhase::MeasuringCandidate,
    ] {
        runtime.transition_runtime_phase(phase, "test").unwrap();
    }

    let error = runtime.rollback_on_stop("stop").unwrap_err();

    assert!(error.to_string().contains("was not verified"), "{error:#}");
    assert!(runtime.has_active_experiment());
}
