use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    thread,
};

use super::*;

#[test]
fn a_failed_token_does_not_leave_an_already_settled_one_to_be_replayed() {
    let dir = std::env::temp_dir().join(format!(
        "stutter-resync-partial-{}",
        crate::audit::unix_nanos_now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let socket_path = dir.join("worker.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    // The first rollback is answered; the second connection closes without a reply.
    let worker = thread::spawn(move || {
        for answer in [true, false] {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            BufReader::new(stream.try_clone().unwrap())
                .read_line(&mut request)
                .unwrap();
            if answer {
                stream
                    .write_all(b"{\"status\":\"rollback\",\"result\":{\"affected_tasks\":1}}\n")
                    .unwrap();
            }
        }
    });

    let journal_path = dir.join("controller.json");
    crate::autotune::controller_journal::write_controller_journal_clean(&journal_path).unwrap();
    let ledger_path = crate::autotune::kept_ledger::kept_ledger_path(&journal_path);
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: dir.join("restore.json"),
        affected_tasks: 1,
        applied: Vec::new(),
    };
    let candidate = CandidateAction::cpu_affinity_profile_for(
        crate::profiles::Profile {
            name: "kept-resync-partial".to_owned(),
            rules: Vec::new(),
        },
        1234,
        crate::autotune::objective::ObjectiveKind::GameRunnableLatency,
    );
    let baseline = fake_live_experiment(candidate.clone()).baseline_score;
    let kept: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|name| {
            let experiment_id = ExperimentId::new(name);
            crate::autotune::kept_ledger::record_kept(
                &ledger_path,
                crate::autotune::kept_ledger::KeptLedgerEntry {
                    boot_id: Some(stutter_core::boot::current_boot_id().unwrap()),
                    experiment_id: experiment_id.clone(),
                    action_id: crate::actions::ActionId::new(name.to_owned()),
                    candidate: candidate.candidate_name().to_owned(),
                    rollback_token: token.clone(),
                    mode: Some(DaemonMode::ApplyMediumRisk),
                    safety_class: Some(SafetyClass::ReversibleMediumRisk),
                    worker_managed: Some(true),
                    worker_plan_json: Some("{}".to_owned()),
                    kept_unix_nanos: 1,
                    restore_acknowledged: false,
                },
            )
            .unwrap();
            crate::autotune::kept::KeptCandidateState::new(
                experiment_id,
                candidate.clone(),
                baseline.clone(),
                baseline.clone(),
                token.clone(),
                1,
                "kept for partial resync",
            )
        })
        .collect();
    let mut daemon_config = daemon_config_for_runtime_mode(
        DaemonMode::ApplyMediumRisk,
        ActionSource::AutotuneRuntime,
        Some(1234),
        None,
    );
    daemon_config.autotune.worker_only_mutation = true;
    daemon_config.autotune.privileged_worker_socket = Some(socket_path);
    let mut config = AutotuneRuntimeConfig::from_daemon_config(daemon_config, None);
    config.history_log = None;
    config.controller_journal_path = Some(journal_path);
    let mut runtime = AutotuneRuntime::new(config);

    let error = runtime
        .retire_kept_actions_for_resync(&kept)
        .unwrap_err()
        .to_string();
    worker.join().unwrap();

    assert!(error.starts_with("second: "), "{error}");
    let remaining: Vec<_> = crate::autotune::kept_ledger::read_kept_ledger(&ledger_path)
        .unwrap()
        .entries
        .into_iter()
        .map(|entry| entry.experiment_id)
        .collect();
    assert_eq!(remaining, vec![ExperimentId::new("second")]);
    std::fs::remove_dir_all(dir).unwrap();
}
