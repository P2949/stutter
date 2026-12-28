//! The startup-recovery gate every long-running entry point passes before it plans anything.
use super::{StartupRecoveryConfig, StartupRecoveryOutcome, recover_controller_journal_on_startup};
use crate::autotune::runtime::AutotuneRuntimeConfig;

/// Restore what a previous controller left applied, then report what happened. A fault means a
/// token could not be restored: the caller must not start, because new work would bury it.
pub fn recover_before_start(
    config: StartupRecoveryConfig,
) -> anyhow::Result<StartupRecoveryOutcome> {
    let worker_only = config.worker_only_mutation;
    let journal_path = config.journal_path.clone();
    let mut worker = Ok(0);
    if worker_only {
        let socket = config.privileged_worker_socket.as_deref().ok_or_else(|| {
            anyhow::anyhow!("worker-only recovery requires an external worker socket")
        })?;
        crate::daemon::privilege::wait_for_privileged_worker_socket_with_timing(
            socket,
            std::time::Duration::from_millis(
                crate::daemon::config::DEFAULT_PRIVILEGED_WORKER_SOCKET_READY_TIMEOUT_MS,
            ),
            std::time::Duration::from_millis(
                crate::daemon::config::DEFAULT_PRIVILEGED_WORKER_SOCKET_READY_RETRY_MS,
            ),
        )?;
        // The root worker's own ledger settles first: a controller journal that cannot be read must
        // not be the only thing standing between a moved task and its restoration.
        worker = crate::daemon::privilege::UnixSocketPrivilegedActionService::new(socket)
            .settle_issued_tokens();
    }
    let outcome = settle_worker(worker, || recover_controller_journal_on_startup(config))?;
    match &outcome {
        StartupRecoveryOutcome::Recovered {
            experiment_id,
            action_id,
            affected_tasks,
            manual_restore_command,
        } => log::info!(
            "autotune startup recovery: rolled back interrupted action experiment_id={experiment_id} action_id={action_id} affected_tasks={affected_tasks} manual_restore_command=\"{manual_restore_command}\""
        ),
        StartupRecoveryOutcome::Faulted {
            experiment_id,
            action_id,
            manual_restore_command,
            reason,
        } => {
            log::error!(
                "autotune startup recovery faulted: experiment_id={experiment_id} action_id={action_id} reason={reason}"
            );
            log::error!("manual restore command: {manual_restore_command}");
            anyhow::bail!(
                "autotune startup recovery failed; controller is Faulted; manual restore command: {manual_restore_command}"
            );
        }
        StartupRecoveryOutcome::RollbackDisabled {
            experiment_id,
            action_id,
            manual_restore_command,
        } => log::warn!(
            "autotune startup recovery: rollback_on_crash_recovery=false; leaving applied journal in place experiment_id={experiment_id} action_id={action_id} manual_restore_command=\"{manual_restore_command}\""
        ),
        StartupRecoveryOutcome::ApplyingWithoutRollback {
            experiment_id,
            action_id,
        } => {
            // The worker settles every token it issued before this point. Without it, nothing
            // knows what was written, and the next apply would overwrite the only record.
            anyhow::ensure!(
                worker_only,
                "autotune startup recovery: journal records an apply without a rollback token experiment_id={experiment_id} action_id={action_id}; no automatic restore is possible. Check the target, then move {} aside",
                journal_path.display()
            );
            log::warn!(
                "autotune startup recovery: journal without rollback token experiment_id={experiment_id} action_id={action_id}; the worker holds its own tokens"
            );
        }
        StartupRecoveryOutcome::Clean => {}
    }
    Ok(outcome)
}

/// The controller journal is attempted whatever the worker's own ledger reported.
fn settle_worker(
    worker: anyhow::Result<usize>,
    journal: impl FnOnce() -> anyhow::Result<StartupRecoveryOutcome>,
) -> anyhow::Result<StartupRecoveryOutcome> {
    let outcome = journal();
    match (worker, outcome) {
        (Ok(settled), outcome) => {
            if settled > 0 {
                log::warn!("autotune startup: the worker settled {settled} token(s) it had issued");
            }
            outcome
        }
        (Err(worker), Ok(_)) => Err(worker),
        (Err(worker), Err(journal)) => Err(worker.context(format!(
            "controller journal recovery also failed: {journal:#}"
        ))),
    }
}

/// The recovery inputs of a live session: the same journal, history and worker socket it will use.
pub fn startup_recovery_config_for_runtime(
    config: &AutotuneRuntimeConfig,
) -> StartupRecoveryConfig {
    let defaults = StartupRecoveryConfig::default();
    let autotune = &config.daemon_config.autotune;
    StartupRecoveryConfig {
        rollback_on_crash_recovery: autotune.rollback_on_crash_recovery,
        worker_only_mutation: autotune.worker_only_mutation,
        journal_path: config
            .controller_journal_path
            .clone()
            .unwrap_or(defaults.journal_path),
        history_path: config.history_log.clone().unwrap_or(defaults.history_path),
        // A worker that is already listening restores what the controller cannot.
        privileged_worker_socket: autotune
            .privileged_worker_socket
            .clone()
            .or_else(|| crate::daemon::privilege::default_privileged_worker_socket_path().ok())
            .filter(|path| autotune.worker_only_mutation || path.exists()),
        ..defaults
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_reads_the_session_s_own_journal_and_history() {
        let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(1234), None);
        config.controller_journal_path = Some("/run/x/controller.json".into());
        config.history_log = Some("/run/x/history.jsonl".into());
        let recovery = startup_recovery_config_for_runtime(&config);
        assert_eq!(
            recovery.journal_path,
            std::path::PathBuf::from("/run/x/controller.json")
        );
        assert_eq!(
            recovery.history_path,
            std::path::PathBuf::from("/run/x/history.jsonl")
        );
        assert!(recovery.rollback_on_crash_recovery);
    }

    #[test]
    fn a_worker_failure_does_not_stop_journal_recovery_and_both_are_reported() {
        let attempted = std::cell::Cell::new(false);
        let error = settle_worker(Err(anyhow::anyhow!("worker token stuck")), || {
            attempted.set(true);
            Err(anyhow::anyhow!("journal unreadable"))
        })
        .unwrap_err();
        assert!(attempted.get());
        let text = format!("{error:#}");
        assert!(
            text.contains("worker token stuck") && text.contains("journal unreadable"),
            "{text}"
        );
        assert!(
            settle_worker(Err(anyhow::anyhow!("stuck")), || Ok(
                StartupRecoveryOutcome::Clean
            ))
            .is_err()
        );
    }

    #[test]
    fn an_apply_without_a_token_stops_a_start_that_has_no_worker_and_is_kept() {
        let dir = std::env::temp_dir().join(format!(
            "stutter-gate-tokenless-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let journal_path = dir.join("controller_journal.json");
        crate::autotune::controller_journal::write_controller_journal_applying(
            &journal_path,
            crate::autotune::experiment::ExperimentId::new("experiment-a"),
            crate::actions::ActionId::try_new("action-a").unwrap(),
        )
        .unwrap();
        let config = StartupRecoveryConfig {
            journal_path: journal_path.clone(),
            audit_path: dir.join("audit.jsonl"),
            history_path: dir.join("history.jsonl"),
            state_snapshot_path: dir.join("state.json"),
            ..StartupRecoveryConfig::default()
        };
        let error = recover_before_start(config).unwrap_err().to_string();
        assert!(error.contains("experiment-a"), "{error}");
        assert!(error.contains("controller_journal.json"), "{error}");
        let record =
            crate::autotune::controller_journal::read_controller_journal(&journal_path).unwrap();
        assert!(record.may_have_mutated_system());
    }

    #[test]
    fn a_clean_journal_passes_the_gate_and_a_missing_one_is_clean() {
        let dir = std::env::temp_dir().join(format!(
            "stutter-gate-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let config = StartupRecoveryConfig {
            journal_path: dir.join("controller_journal.json"),
            audit_path: dir.join("audit.jsonl"),
            history_path: dir.join("history.jsonl"),
            state_snapshot_path: dir.join("state.json"),
            ..StartupRecoveryConfig::default()
        };
        assert_eq!(
            recover_before_start(config).unwrap(),
            StartupRecoveryOutcome::Clean
        );
    }
}

#[cfg(test)]
mod missing_restore_file {
    use super::super::*;

    #[test]
    fn a_restore_file_that_is_gone_means_the_restore_already_happened() {
        let token = RollbackToken::CpuAffinityRestoreFile {
            path: std::env::temp_dir().join(format!(
                "stutter-gone-restore-{}-{}.json",
                std::process::id(),
                crate::audit::unix_nanos_now()
            )),
            affected_tasks: 3,
            applied: Vec::new(),
        };
        let summary = RealStartupRecoveryRollbackExecutor::default()
            .rollback(&token)
            .unwrap();
        assert_eq!(summary.affected_tasks, 0);
        assert!(
            summary.message.contains("already restored"),
            "{}",
            summary.message
        );
    }
}
