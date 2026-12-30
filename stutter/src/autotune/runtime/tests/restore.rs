use super::*;

#[test]
fn rollback_token_config_tids_include_every_task_scoped_token_family() {
    let identity = crate::actions::TaskRestoreIdentity::observed(
        77,
        Some(70),
        Some("game".to_owned()),
        Some(7),
        None,
    );
    let cases = [
        crate::actions::RollbackToken::NiceRestore {
            records: vec![crate::actions::NiceRestoreRecord::new(identity.clone(), 0)],
        },
        crate::actions::RollbackToken::IoPrioRestore {
            records: vec![crate::actions::IoPrioRestoreRecord::new(
                identity.clone(),
                0,
            )],
        },
        crate::actions::RollbackToken::UclampRestore {
            records: vec![crate::actions::UclampRestoreRecord::new(
                identity.clone(),
                0,
                1024,
            )],
        },
        crate::actions::RollbackToken::CgroupRestore {
            records: vec![crate::actions::CgroupRestoreRecord::new(
                identity,
                std::path::PathBuf::from("/old"),
            )],
            cpuset: None,
            transaction: None,
        },
    ];

    for token in &cases {
        assert_eq!(
            super::super::rollback_targets::rollback_token_config_tids(token),
            vec![77]
        );
    }
}

#[test]
fn active_experiment_unknown_config_faults_instead_of_nooping() {
    let mut runtime = runtime();

    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-unknown-active-config".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );

    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(candidate));

    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("unknown active config should produce a recovery decision");

    match decision {
        AutotuneDecision::Fault { reason } => {
            assert!(reason.contains("active_config_unknown"));
            assert!(reason.contains("live state could not be verified"));
            assert!(reason.contains("recovery_decision=fault_require_manual_restore"));
        }
        other => panic!("expected Fault, got {other:?}"),
    }
}

#[test]
fn simulated_fake_candidate_unknown_active_config_noops() {
    let mut config =
        AutotuneRuntimeConfig::observe(None, Some(1234), None).with_simulated_action_effects();
    config.history_log = None;
    let mut runtime = AutotuneRuntime::new(config);

    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-simulated".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );

    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(candidate));

    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime.active_experiment_external_mutation_decision(&observation);

    assert!(decision.is_none());
}

#[test]
fn active_experiment_unknown_config_restore_policy_reverts() {
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyLowRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Restore;

    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;

    let mut runtime = AutotuneRuntime::new(config);

    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-unknown-active-config".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );

    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(candidate));

    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("unknown active config should produce a recovery decision");

    match decision {
        AutotuneDecision::Revert {
            experiment_id,
            reason,
        } => {
            assert_eq!(experiment_id.as_str(), "experiment-unknown-active-config");
            assert!(reason.contains("active_config_unknown"));
            assert!(reason.contains("recovery_decision=restore_expected_state"));
        }
        other => panic!("expected Revert, got {other:?}"),
    }
}

#[test]
fn active_experiment_unknown_config_resync_policy_abandons_experiment() {
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyLowRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Resync;

    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;

    let mut runtime = AutotuneRuntime::new(config);

    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-unknown-active-config".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let controller_candidate = candidate.clone();

    runtime
        .live_experiments
        .set_current_for_tests(fake_live_experiment(candidate));

    runtime.controller.state.active_experiment =
        Some(crate::autotune::controller::ActiveExperiment {
            baseline_signals: Default::default(),
            experiment_id: ExperimentId::new("experiment-unknown-active-config"),
            candidate: controller_candidate,
            baseline_score: WindowScore {
                started_unix_nanos: 100,
                finished_unix_nanos: 200,
                interval_count: 1,
                scored_samples: 100,
                scored_task_count: 1,
                score: StutterScore {
                    total: 500,
                    ..StutterScore::default()
                },
            },
        });
    runtime.controller.state.phase = ControllerPhase::Measuring;

    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("unknown active config should produce a recovery decision");

    match decision {
        AutotuneDecision::Noop { reason } => {
            assert!(reason.contains("active_config_unknown"));
            assert!(reason.contains("abandoned_active_experiment=true"));
        }
        other => panic!("expected Noop, got {other:?}"),
    }

    assert!(!runtime.has_active_experiment());
    assert!(runtime.controller.state.active_experiment.is_none());
    assert_eq!(runtime.controller.state.phase, ControllerPhase::Observing);
}

#[test]
fn external_resync_keeps_a_worker_mutation_when_durable_retirement_is_unavailable() {
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Resync;
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    config.controller_journal_path = Some(std::env::temp_dir().join(format!(
        "stutter-resync-{}.json",
        crate::audit::unix_nanos_now()
    )));
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "medium-risk-resync".to_owned(),
            rules: Vec::new(),
        },
        1234,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    let mut experiment = fake_live_experiment(candidate.clone());
    experiment.mode = DaemonMode::ApplyMediumRisk;
    experiment.safety_class = SafetyClass::ReversibleMediumRisk;
    runtime.live_experiments.set_current_for_tests(experiment);
    runtime.controller.state.active_experiment =
        Some(crate::autotune::controller::ActiveExperiment {
            baseline_signals: Default::default(),
            experiment_id: ExperimentId::new("experiment-unknown-active-config"),
            candidate,
            baseline_score: WindowScore {
                started_unix_nanos: 100,
                finished_unix_nanos: 200,
                interval_count: 1,
                scored_samples: 100,
                scored_task_count: 1,
                score: StutterScore::default(),
            },
        });

    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());
    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("external mutation should produce a decision");

    match decision {
        AutotuneDecision::Fault { reason } => {
            assert!(
                reason.contains("external_mutation_retirement_failed"),
                "{reason}"
            );
        }
        other => panic!("expected a fail-closed Fault, got {other:?}"),
    }
    assert!(runtime.has_active_experiment());
    assert!(runtime.controller.state.active_experiment.is_some());
}

#[test]
fn accepted_external_resync_rolls_back_worker_token_before_retiring_journal() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        thread,
    };

    let dir = std::env::temp_dir().join(format!(
        "stutter-resync-success-{}",
        crate::audit::unix_nanos_now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("worker.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let worker = thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!("worker did not receive Rollback before timeout: {error}"),
            }
        };
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert!(request.contains("\"request\":\"rollback\""), "{request}");
        stream
            .write_all(b"{\"status\":\"rollback\",\"result\":{\"affected_tasks\":1}}\n")
            .unwrap();
    });

    let journal_path = dir.join("controller.json");
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Resync;
    daemon_config.autotune.privileged_worker_socket = Some(socket_path);
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    config.controller_journal_path = Some(journal_path.clone());
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "medium-risk-resync".to_owned(),
            rules: Vec::new(),
        },
        1234,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    let mut experiment = fake_live_experiment(candidate.clone());
    experiment.mode = DaemonMode::ApplyMediumRisk;
    experiment.safety_class = SafetyClass::ReversibleMediumRisk;
    runtime.live_experiments.set_current_for_tests(experiment);
    runtime.controller.state.active_experiment =
        Some(crate::autotune::controller::ActiveExperiment {
            baseline_signals: Default::default(),
            experiment_id: ExperimentId::new("experiment-unknown-active-config"),
            candidate,
            baseline_score: WindowScore {
                started_unix_nanos: 100,
                finished_unix_nanos: 200,
                interval_count: 1,
                scored_samples: 100,
                scored_task_count: 1,
                score: StutterScore::default(),
            },
        });
    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("external mutation should produce a decision");
    worker.join().unwrap();

    assert!(
        matches!(decision, AutotuneDecision::Noop { .. }),
        "{decision:?}"
    );
    assert!(!runtime.has_active_experiment());
    assert!(runtime.controller.state.active_experiment.is_none());
    assert!(
        crate::autotune::controller_journal::read_controller_journal(&journal_path)
            .unwrap()
            .is_clean()
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn accepted_external_resync_reports_journal_retirement_failure_and_keeps_recovery_record() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::{fs::PermissionsExt, net::UnixListener},
        thread,
    };

    let dir = std::env::temp_dir().join(format!(
        "stutter-resync-retirement-failure-{}",
        crate::audit::unix_nanos_now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("worker.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let worker_dir = dir.clone();
    let worker = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert!(request.contains("\"request\":\"rollback\""), "{request}");
        std::fs::set_permissions(&worker_dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        stream
            .write_all(b"{\"status\":\"rollback\",\"result\":{\"affected_tasks\":1}}\n")
            .unwrap();
    });

    let journal_path = dir.join("controller.json");
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: dir.join("restore.json"),
        affected_tasks: 1,
        applied: Vec::new(),
    };
    crate::autotune::controller_journal::write_controller_journal_record(
        &journal_path,
        &crate::autotune::controller_journal::ControllerJournalRecord::applied(
            ExperimentId::new("experiment-unknown-active-config"),
            crate::actions::ActionId::new("medium-risk-resync".to_owned()),
            token,
        ),
    )
    .unwrap();
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Resync;
    daemon_config.autotune.privileged_worker_socket = Some(socket_path);
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    config.controller_journal_path = Some(journal_path.clone());
    let mut runtime = AutotuneRuntime::new(config);
    let candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "medium-risk-resync".to_owned(),
            rules: Vec::new(),
        },
        1234,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    let mut experiment = fake_live_experiment(candidate.clone());
    experiment.mode = DaemonMode::ApplyMediumRisk;
    experiment.safety_class = SafetyClass::ReversibleMediumRisk;
    runtime.live_experiments.set_current_for_tests(experiment);
    runtime.controller.state.active_experiment =
        Some(crate::autotune::controller::ActiveExperiment {
            baseline_signals: Default::default(),
            experiment_id: ExperimentId::new("experiment-unknown-active-config"),
            candidate,
            baseline_score: WindowScore {
                started_unix_nanos: 100,
                finished_unix_nanos: 200,
                interval_count: 1,
                scored_samples: 100,
                scored_task_count: 1,
                score: StutterScore::default(),
            },
        });
    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.active_config_snapshot = Some(ActiveConfigSnapshot::default());

    let decision = runtime
        .active_experiment_external_mutation_decision(&observation)
        .expect("external mutation should produce a decision");
    worker.join().unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();

    assert!(
        matches!(decision, AutotuneDecision::Fault { ref reason } if reason.contains("external_mutation_retirement_failed")),
        "{decision:?}"
    );
    assert!(runtime.has_active_experiment());
    assert!(runtime.controller.state.active_experiment.is_some());
    let record =
        crate::autotune::controller_journal::read_controller_journal(&journal_path).unwrap();
    assert_eq!(
        record.state,
        crate::autotune::controller_journal::ControllerJournalState::Applied
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn accepted_external_resync_settles_and_retires_each_worker_managed_kept_entry() {
    use std::{
        io::{BufRead, BufReader, Write},
        os::unix::net::UnixListener,
        thread,
    };

    let dir = std::env::temp_dir().join(format!(
        "stutter-resync-kept-{}",
        crate::audit::unix_nanos_now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("worker.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let worker = thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut stream, _) = loop {
            match listener.accept() {
                Ok(accepted) => break accepted,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(error) => panic!("worker did not receive Rollback before timeout: {error}"),
            }
        };
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert!(request.contains("\"request\":\"rollback\""), "{request}");
        stream
            .write_all(b"{\"status\":\"rollback\",\"result\":{\"affected_tasks\":1}}\n")
            .unwrap();
    });

    let journal_path = dir.join("controller.json");
    crate::autotune::controller_journal::write_controller_journal_clean(&journal_path).unwrap();
    let experiment_id = ExperimentId::new("kept-worker-resync");
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: dir.join("restore.json"),
        affected_tasks: 1,
        applied: Vec::new(),
    };
    let candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "medium-risk-kept-resync".to_owned(),
            rules: Vec::new(),
        },
        1234,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    let baseline = fake_live_experiment(candidate.clone()).baseline_score;
    let kept = crate::autotune::kept::KeptCandidateState::new(
        experiment_id.clone(),
        candidate.clone(),
        baseline.clone(),
        baseline,
        token.clone(),
        1,
        "kept for resync regression",
    );
    crate::autotune::kept_ledger::record_kept(
        &crate::autotune::kept_ledger::kept_ledger_path(&journal_path),
        crate::autotune::kept_ledger::KeptLedgerEntry {
            boot_id: Some(stutter_core::boot::current_boot_id().unwrap()),
            experiment_id: experiment_id.clone(),
            action_id: crate::actions::ActionId::new("medium-risk-kept-resync".to_owned()),
            candidate: candidate.candidate_name().to_owned(),
            rollback_token: token,
            mode: Some(DaemonMode::ApplyMediumRisk),
            safety_class: Some(SafetyClass::ReversibleMediumRisk),
            worker_managed: Some(true),
            worker_plan_json: Some("{}".to_owned()),
            kept_unix_nanos: 1,
            restore_acknowledged: false,
        },
    )
    .unwrap();
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.worker_only_mutation = true;
    daemon_config.autotune.external_mutation_policy = ExternalMutationPolicy::Resync;
    daemon_config.autotune.privileged_worker_socket = Some(socket_path);
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    config.controller_journal_path = Some(journal_path.clone());
    let mut runtime = AutotuneRuntime::new(config);

    runtime
        .retire_kept_actions_for_resync(std::slice::from_ref(&kept))
        .unwrap();
    worker.join().unwrap();

    let ledger = crate::autotune::kept_ledger::read_kept_ledger(
        &crate::autotune::kept_ledger::kept_ledger_path(&journal_path),
    )
    .unwrap();
    assert!(ledger.entries.is_empty());
    assert!(
        crate::autotune::controller_journal::read_controller_journal(&journal_path)
            .unwrap()
            .is_clean()
    );

    // A controller that restarts over the same files finds nothing left to replay.
    #[derive(Default)]
    struct Replay(usize);
    impl crate::autotune::startup_recovery::StartupRecoveryRollbackExecutor for Replay {
        fn rollback(
            &mut self,
            _: &RollbackToken,
        ) -> anyhow::Result<crate::autotune::startup_recovery::StartupRecoveryRollbackSummary>
        {
            self.0 += 1;
            anyhow::bail!("a retired token was replayed")
        }
    }
    let mut replay = Replay::default();
    let outcome = crate::autotune::startup_recovery::recover_controller_journal_with_executor(
        crate::autotune::startup_recovery::StartupRecoveryConfig {
            journal_path: journal_path.clone(),
            audit_path: dir.join("audit.jsonl"),
            history_path: dir.join("history.jsonl"),
            state_snapshot_path: dir.join("daemon-state.json"),
            ..Default::default()
        },
        &mut replay,
    )
    .unwrap();
    assert_eq!(replay.0, 0);
    assert_eq!(
        outcome,
        crate::autotune::startup_recovery::StartupRecoveryOutcome::Clean
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn runtime_rollback_on_stop_noops_without_active_experiment() {
    let mut runtime = runtime();

    let snapshot = runtime.rollback_on_stop("daemon stop").unwrap();

    assert!(snapshot.is_none());
    assert!(!runtime.has_active_experiment());
}
