use std::fs;

use super::*;
use crate::{
    actions::{
        CgroupRestoreRecord, CpuPowerRestoreRecord, GpuPowerRestoreRecord, IoPrioRestoreRecord,
        IrqAffinityRestoreRecord, NiceRestoreRecord, TaskRestoreIdentity, UclampRestoreRecord,
        VmKnobRestoreRecord,
    },
    autotune::controller_journal::{
        ControllerJournalRecord, ControllerJournalState, write_controller_journal_applied,
        write_controller_journal_applying, write_controller_journal_clean,
        write_controller_journal_record,
    },
};

#[derive(Default)]
struct FakeRollbackExecutor {
    calls: usize,
    fail: bool,
    affected_tasks: usize,
}

impl StartupRecoveryRollbackExecutor for FakeRollbackExecutor {
    fn rollback(
        &mut self,
        _token: &RollbackToken,
    ) -> anyhow::Result<StartupRecoveryRollbackSummary> {
        self.calls += 1;

        if self.fail {
            anyhow::bail!("intentional recovery rollback failure");
        }

        Ok(StartupRecoveryRollbackSummary {
            affected_tasks: self.affected_tasks,
            message: format!("fake restored={}", self.affected_tasks),
        })
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "stutter-startup-recovery-test-{name}-{}-{}",
        std::process::id(),
        crate::audit::unix_nanos_now()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn experiment_id(value: &str) -> crate::autotune::experiment::ExperimentId {
    crate::autotune::experiment::ExperimentId::try_new(value).unwrap()
}

fn action_id(value: &str) -> crate::actions::ActionId {
    crate::actions::ActionId::try_new(value).unwrap()
}

fn rollback_token() -> RollbackToken {
    RollbackToken::CpuAffinityRestoreFile {
        path: crate::affinity::default_restore_path(),
        affected_tasks: 31,
        applied: Vec::new(),
    }
}

fn config_for_dir(dir: &Path, rollback_on_crash_recovery: bool) -> StartupRecoveryConfig {
    StartupRecoveryConfig {
        rollback_on_crash_recovery,
        journal_path: dir.join("controller_journal.json"),
        audit_path: dir.join("audit.jsonl"),
        history_path: dir.join("history.jsonl"),
        state_snapshot_path: dir.join("daemon_state.json"),
        privileged_worker_socket: None,
        worker_only_mutation: false,
    }
}

fn read_daemon_state_snapshot(path: &Path) -> DaemonState {
    crate::daemon::state::load_daemon_state(path).unwrap()
}

mod journal_read;

mod restore;

mod real_affinity;

mod capabilities;
