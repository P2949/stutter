use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    autotune::{
        controller_journal::default_controller_journal_path,
        kept_ledger::{kept_ledger_path, read_kept_ledger},
    },
    commands::input::DaemonResyncStateCommandInput,
    daemon::state::{
        DaemonDecisionState, DaemonPhase, DaemonState, DaemonStateSnapshotWriter,
        default_daemon_state_snapshot_path, load_daemon_state,
    },
};

const DAEMON_EMERGENCY_RESTORE_COMMAND: &str = "stutter daemon emergency-restore";

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct DaemonResyncStateOutcome {
    pub dry_run: bool,
    pub state_path: PathBuf,
    pub state_loaded: bool,
    pub abandoned_active_experiment: bool,
    pub abandoned_active_rollback: bool,
    pub abandoned_profile_count: usize,
    pub wrote_state: bool,
    pub decision: String,
    /// Kept actions still in the durable ledger. This command holds no privilege to settle their tokens, so it
    /// never retires them: the daemon can still restore each one.
    pub retained_kept_actions: Vec<String>,
}

pub fn run_resync_state_command(input: DaemonResyncStateCommandInput) -> anyhow::Result<()> {
    let state_path = default_daemon_state_snapshot_path();
    let outcome = run_resync_state_command_with_path(
        &state_path,
        &default_controller_journal_path(),
        input.dry_run,
    )?;

    if input.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", render_resync_state_text(&outcome));
    }

    Ok(())
}

pub fn run_resync_state_command_with_path(
    state_path: &Path,
    journal_path: &Path,
    dry_run: bool,
) -> anyhow::Result<DaemonResyncStateOutcome> {
    // An unreadable ledger is not an empty one: nothing is rewritten.
    let retained_kept_actions: Vec<String> = read_kept_ledger(&kept_ledger_path(journal_path))?
        .entries
        .into_iter()
        .map(|entry| entry.experiment_id.to_string())
        .collect();
    let state_loaded = state_path.exists();
    let state = if state_loaded {
        load_daemon_state(state_path)?
    } else {
        DaemonState::default()
    };

    let abandoned_active_experiment = state.active_experiment.is_some();
    let abandoned_active_rollback = state.active_rollback.is_some();
    let abandoned_profile_count = state.profile_memory.profiles.len();
    let mut resynced = state;
    resynced.active_experiment = None;
    resynced.active_rollback = None;
    resynced.cooldown_until_unix_nanos = None;
    resynced.faulted = None;
    resynced.degraded.clear();
    resynced.profile_memory.profiles.clear();
    resynced.phase = DaemonPhase::Observe;
    resynced.last_decision = Some(DaemonDecisionState {
        decision: "daemon_resync_state".to_owned(),
        reason: if retained_kept_actions.is_empty() {
            "accepted external mutation and abandoned stale daemon action state".to_owned()
        } else {
            format!(
                "abandoned stale daemon action state; {} kept actions remain in the durable ledger",
                retained_kept_actions.len()
            )
        },
        unix_nanos: Some(crate::audit::unix_nanos_now()),
        diagnostic_current_raw_score_total: None,
        candidate_count: None,
        top_denied_reason: None,
        planner: None,
        situation: None,
        focus_kind: None,
    });

    let wrote_state = !dry_run;
    if !dry_run {
        DaemonStateSnapshotWriter::new(state_path).write(&resynced)?;
    }

    Ok(DaemonResyncStateOutcome {
        dry_run,
        state_path: state_path.to_path_buf(),
        state_loaded,
        abandoned_active_experiment,
        abandoned_active_rollback,
        abandoned_profile_count,
        wrote_state,
        decision: resynced
            .last_decision
            .as_ref()
            .map(|decision| decision.decision.clone())
            .unwrap_or_else(|| "daemon_resync_state".to_owned()),
        retained_kept_actions,
    })
}

pub fn render_resync_state_text(outcome: &DaemonResyncStateOutcome) -> String {
    let mut text = format!(
        "daemon resync-state summary: dry_run={} state_loaded={} wrote_state={} abandoned_active_experiment={} abandoned_active_rollback={} abandoned_profiles={} state_path={}\n",
        outcome.dry_run,
        outcome.state_loaded,
        outcome.wrote_state,
        outcome.abandoned_active_experiment,
        outcome.abandoned_active_rollback,
        outcome.abandoned_profile_count,
        outcome.state_path.display()
    );
    if !outcome.retained_kept_actions.is_empty() {
        text.push_str(&format!(
            "not retired: {} kept actions remain in the durable ledger and can still be restored ({}): {}\n",
            outcome.retained_kept_actions.len(),
            DAEMON_EMERGENCY_RESTORE_COMMAND,
            outcome.retained_kept_actions.join(", ")
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{
        actions::SafetyClass,
        daemon::{
            policy::DaemonMode,
            state::{DaemonExperimentState, DaemonProfileMemory, DaemonWorkloadProfile},
        },
    };

    fn temp_state_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "stutter-resync-state-{name}-{}-{}.json",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        path
    }

    #[test]
    fn resync_state_dry_run_reports_without_writing() {
        let path = temp_state_path("dry-run");
        let outcome =
            run_resync_state_command_with_path(&path, &path.with_extension("journal"), true)
                .unwrap();

        assert!(outcome.dry_run);
        assert!(!outcome.state_loaded);
        assert!(!outcome.wrote_state);
        assert!(!path.exists());
    }

    #[test]
    fn resync_state_abandons_stale_action_state() {
        let path = temp_state_path("apply");
        let mut state = DaemonState {
            mode: DaemonMode::ApplyLowRisk,
            phase: DaemonPhase::Faulted,
            active_experiment: Some(DaemonExperimentState {
                experiment_id: crate::autotune::experiment::ExperimentId::new("exp"),
                action_id: crate::actions::ActionId::new("action"),
                candidate_name: Some("candidate".to_owned()),
                mode: DaemonMode::ApplyLowRisk,
                safety_class: SafetyClass::ReversibleLowRisk,
                started_unix_nanos: Some(1),
            }),
            profile_memory: DaemonProfileMemory {
                profiles: vec![DaemonWorkloadProfile {
                    workload_identity_hash: "hash".to_owned(),
                    workload_label: None,
                    candidate_name: "candidate".to_owned(),
                    action_id: crate::actions::ActionId::new("action"),
                    action_kind: "fake".to_owned(),
                    safety_class: SafetyClass::ReversibleLowRisk,
                    kept_unix_nanos: 1,
                    last_validated_unix_nanos: Some(1),
                    diagnostic_baseline_raw_score_total: None,
                    diagnostic_candidate_raw_score_total: None,
                    score_delta: 0,
                    confidence_milli: 1000,
                    environment: Default::default(),
                    partition: Default::default(),
                }],
            },
            ..DaemonState::default()
        };
        state.active_rollback = Some(crate::daemon::state::DaemonRollbackState {
            action_id: crate::actions::ActionId::new("action"),
            mode: DaemonMode::ApplyLowRisk,
            safety_class: SafetyClass::ReversibleLowRisk,
            rollback_available: true,
            token: None,
            manual_restore_command: Some("restore".to_owned()),
        });
        DaemonStateSnapshotWriter::new(&path).write(&state).unwrap();

        // A kept action in the ledger beside the journal is reported and left there.
        let dir = path.with_extension("journal-dir");
        fs::create_dir_all(&dir).unwrap();
        let journal = dir.join("journal.json");
        let ledger = kept_ledger_path(&journal);
        crate::autotune::kept_ledger::record_kept(
            &ledger,
            crate::autotune::kept_ledger::KeptLedgerEntry {
                boot_id: stutter_core::boot::current_boot_id().ok(),
                experiment_id: crate::autotune::experiment::ExperimentId::new("kept-one"),
                action_id: crate::actions::ActionId::new("action"),
                candidate: "candidate".to_owned(),
                rollback_token: crate::actions::RollbackToken::NiceRestore {
                    records: Vec::new(),
                },
                mode: None,
                safety_class: None,
                worker_managed: None,
                worker_plan_json: None,
                kept_unix_nanos: 1,
                restore_acknowledged: false,
            },
        )
        .unwrap();
        let before = fs::read(&ledger).unwrap();
        let outcome = run_resync_state_command_with_path(&path, &journal, false).unwrap();
        assert_eq!(outcome.retained_kept_actions, ["kept-one"]);
        assert_eq!(fs::read(&ledger).unwrap(), before);
        assert!(render_resync_state_text(&outcome).contains("not retired"));
        fs::remove_dir_all(dir).ok();
        let loaded = load_daemon_state(&path).unwrap();

        assert!(outcome.wrote_state);
        assert!(outcome.abandoned_active_experiment);
        assert!(outcome.abandoned_active_rollback);
        assert_eq!(outcome.abandoned_profile_count, 1);
        assert_eq!(loaded.phase, DaemonPhase::Observe);
        assert!(loaded.active_experiment.is_none());
        assert!(loaded.active_rollback.is_none());
        assert!(loaded.profile_memory.profiles.is_empty());

        fs::remove_file(path).ok();
    }
}
