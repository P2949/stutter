use std::fs;

use super::{super::*, support::*};
use crate::{
    actions::*,
    autotune::{
        controller_journal::*,
        experiment::ExperimentId,
        history::*,
        kept_ledger::{KeptLedgerEntry, kept_ledger_path, read_kept_ledger, record_kept},
    },
    daemon::policy::DaemonMode,
};

fn record_kept_entry(
    journal_path: &std::path::Path,
    name: &str,
    token: RollbackToken,
) -> ExperimentId {
    let experiment_id = ExperimentId::try_new(name).unwrap();
    record_kept(
        &kept_ledger_path(journal_path),
        KeptLedgerEntry {
            boot_id: Some(stutter_core::boot::current_boot_id().unwrap()),
            experiment_id: experiment_id.clone(),
            action_id: ActionId::try_new(format!("restore:{name}")).unwrap(),
            candidate: name.to_owned(),
            rollback_token: token,
            mode: Some(DaemonMode::ApplyLowRisk),
            safety_class: Some(SafetyClass::ReversibleLowRisk),
            worker_managed: Some(false),
            worker_plan_json: None,
            kept_unix_nanos: crate::audit::unix_nanos_now(),
            restore_acknowledged: false,
        },
    )
    .unwrap();
    experiment_id
}

#[test]
fn clean_journal_reports_no_active_action() {
    let dir = temp_dir("clean");
    let input = command_input_for_dir(&dir, false);
    write_controller_journal_clean(input.journal_path.as_deref().unwrap()).unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Clean);
    assert_eq!(outcome.restored_actions, 0);
    assert!(outcome.messages[0].contains("no active autotune action"));
    fs::remove_dir_all(dir).ok();
}

#[test]
fn clean_journal_still_restores_and_retires_kept_ledger_entries() {
    let dir = temp_dir("clean-with-kept-ledger");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_clean(&journal_path).unwrap();
    let token = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    let experiment_id = record_kept_entry(&journal_path, "kept-emergency-restore", token);

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Restored);
    assert_eq!(outcome.restored_actions, 1);
    assert!(
        read_kept_ledger(&kept_ledger_path(&journal_path))
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.experiment_id != experiment_id)
    );
    assert!(
        fs::read_to_string(dir.join("audit.jsonl"))
            .unwrap()
            .contains("kept emergency restore succeeded")
    );
    fs::remove_dir_all(dir).ok();
}

#[test]
fn worker_kept_token_without_rollback_plan_faults_and_stays_in_ledger() {
    let dir = temp_dir("worker-kept-missing-plan");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_clean(&journal_path).unwrap();
    let experiment_id = ExperimentId::try_new("worker-kept-missing-plan").unwrap();
    record_kept(
        &kept_ledger_path(&journal_path),
        KeptLedgerEntry {
            boot_id: stutter_core::boot::current_boot_id().ok(),
            experiment_id: experiment_id.clone(),
            action_id: ActionId::try_new("nice:set:1:targets:0").unwrap(),
            candidate: "legacy-worker-token".to_owned(),
            rollback_token: RollbackToken::NiceRestore {
                records: Vec::new(),
            },
            mode: Some(DaemonMode::ApplyLowRisk),
            safety_class: Some(SafetyClass::ReversibleLowRisk),
            worker_managed: Some(true),
            worker_plan_json: None,
            kept_unix_nanos: crate::audit::unix_nanos_now(),
            restore_acknowledged: false,
        },
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Faulted);
    let ledger = read_kept_ledger(&kept_ledger_path(&journal_path)).unwrap();
    assert_eq!(ledger.entries.len(), 1);
    assert_eq!(ledger.entries[0].experiment_id, experiment_id);
    fs::remove_dir_all(dir).ok();
}

#[test]
fn keeping_journal_and_kept_ledger_restore_the_shared_token_only_once() {
    let dir = temp_dir("keeping-shared-token");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    let experiment_id = ExperimentId::try_new("kept-emergency-restore").unwrap();
    let action_id = ActionId::try_new("nice:set:1:targets:0").unwrap();
    let token = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    let mut record = ControllerJournalRecord::for_phase(
        ControllerJournalState::Keeping,
        experiment_id.clone(),
        action_id,
        Some(token.clone()),
    );
    record.worker_managed = Some(false);
    write_controller_journal_record(&journal_path, &record).unwrap();
    record_kept_entry(&journal_path, "kept-emergency-restore", token);

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Restored);
    assert_eq!(outcome.restored_actions, 1);
    assert!(read_controller_journal(&journal_path).unwrap().is_clean());
    assert!(
        read_kept_ledger(&kept_ledger_path(&journal_path))
            .unwrap()
            .entries
            .is_empty()
    );
    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_second_restore_after_the_first_replays_nothing_because_every_token_was_retired() {
    let dir = temp_dir("restart-after-restore");
    let journal_path = command_input_for_dir(&dir, false)
        .journal_path
        .clone()
        .unwrap();
    let token = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    let experiment_id = ExperimentId::try_new("restart-restore").unwrap();
    let mut record = ControllerJournalRecord::for_phase(
        ControllerJournalState::Keeping,
        experiment_id,
        ActionId::try_new("nice:set:1:targets:0").unwrap(),
        Some(token.clone()),
    );
    record.worker_managed = Some(false);
    write_controller_journal_record(&journal_path, &record).unwrap();
    record_kept_entry(&journal_path, "restart-restore", token);

    let first = restore_known_autotune_actions(command_input_for_dir(&dir, false)).unwrap();
    assert_eq!(first.restored_actions, 1);
    // A new process meets only what was persisted: nothing is left to apply again.
    let second = restore_known_autotune_actions(command_input_for_dir(&dir, false)).unwrap();
    assert_eq!(second.restored_actions, 0);
    assert_ne!(second.status, AutotuneRestoreStatus::Restored);
    fs::remove_dir_all(dir).ok();
}

#[test]
fn dry_run_previews_kept_ledger_without_retiring_it() {
    let dir = temp_dir("dry-run-kept-ledger");
    let input = command_input_for_dir(&dir, true);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_clean(&journal_path).unwrap();
    let token = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    let experiment_id = record_kept_entry(&journal_path, "dry-run-kept", token);

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::DryRun);
    assert_eq!(outcome.skipped_actions, 1);
    assert!(
        read_kept_ledger(&kept_ledger_path(&journal_path))
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.experiment_id == experiment_id)
    );
    fs::remove_dir_all(dir).ok();
}

#[test]
fn emergency_restore_attempts_later_kept_tokens_after_an_earlier_failure() {
    let dir = temp_dir("kept-ledger-continue-after-failure");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_clean(&journal_path).unwrap();
    let bad_path = dir.join("bad-restore.json");
    fs::write(&bad_path, b"not valid restore json").unwrap();
    let bad_id = record_kept_entry(
        &journal_path,
        "bad-kept-restore",
        RollbackToken::CpuAffinityRestoreFile {
            path: bad_path,
            affected_tasks: 1,
            applied: Vec::new(),
        },
    );
    let good_id = record_kept_entry(
        &journal_path,
        "good-kept-restore",
        RollbackToken::NiceRestore {
            records: Vec::new(),
        },
    );

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Faulted);
    assert_eq!(outcome.failed_actions, 1);
    assert_eq!(outcome.restored_actions, 1);
    let ledger = read_kept_ledger(&kept_ledger_path(&journal_path)).unwrap();
    assert_eq!(ledger.entries.len(), 1);
    assert_eq!(ledger.entries[0].experiment_id, bad_id);
    assert_ne!(ledger.entries[0].experiment_id, good_id);
    fs::remove_dir_all(dir).ok();
}

#[test]
fn reverted_journal_reports_clean_and_normalizes_journal() {
    let dir = temp_dir("reverted");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    let record = ControllerJournalRecord::for_phase(
        ControllerJournalState::Reverted,
        crate::autotune::experiment::ExperimentId::try_new("experiment-live").unwrap(),
        crate::actions::ActionId::try_new("cpu-affinity-profile:game-main").unwrap(),
        Some(RollbackToken::CpuAffinityRestoreFile {
            path: dir.join("restore.json"),
            affected_tasks: 1,
            applied: Vec::new(),
        }),
    );
    write_controller_journal_record(&journal_path, &record).unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Clean);
    assert_eq!(outcome.restored_actions, 0);
    assert!(read_controller_journal(&journal_path).unwrap().is_clean());
    fs::remove_dir_all(dir).ok();
}

#[test]
fn applying_journal_reports_no_rollback_token() {
    let dir = temp_dir("applying");
    let input = command_input_for_dir(&dir, false);
    write_controller_journal_applying(
        input.journal_path.as_deref().unwrap(),
        crate::autotune::experiment::ExperimentId::try_new("experiment-1").unwrap(),
        crate::actions::ActionId::try_new("cpu-affinity-profile:game-main").unwrap(),
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(
        outcome.status,
        AutotuneRestoreStatus::ApplyingWithoutRollbackToken
    );
    assert_eq!(outcome.skipped_actions, 1);
    assert!(outcome.messages[0].contains("without rollback_token"));
    fs::remove_dir_all(dir).ok();
}

#[test]
fn dry_run_for_applied_journal_does_not_clean_journal() {
    let dir = temp_dir("dry-run");
    let input = command_input_for_dir(&dir, true);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_applied(
        &journal_path,
        crate::autotune::experiment::ExperimentId::try_new("experiment-1").unwrap(),
        crate::actions::ActionId::try_new("nice:set:5:targets:1").unwrap(),
        RollbackToken::NiceRestore {
            records: vec![NiceRestoreRecord::new(
                TaskRestoreIdentity::observed(123, None, Some("test".to_owned()), None, None),
                0,
            )],
        },
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::DryRun);
    assert_eq!(outcome.skipped_actions, 1);
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| { message.contains("sudo renice -n 0 -p 123") })
    );
    assert!(!read_controller_journal(&journal_path).unwrap().is_clean());
    fs::remove_dir_all(dir).ok();
}

#[test]
fn dry_run_for_live_runtime_phases_does_not_clean_journal() {
    for phase in [
        ControllerJournalState::Applying,
        ControllerJournalState::Measuring,
        ControllerJournalState::Keeping,
        ControllerJournalState::Reverting,
    ] {
        let dir = temp_dir(phase.as_str());
        let input = command_input_for_dir(&dir, true);
        let journal_path = input.journal_path.clone().unwrap();
        let record = ControllerJournalRecord::for_phase(
            phase,
            crate::autotune::experiment::ExperimentId::try_new("experiment-live").unwrap(),
            crate::actions::ActionId::try_new("nice:set:5:targets:1").unwrap(),
            Some(RollbackToken::NiceRestore {
                records: vec![NiceRestoreRecord::new(
                    TaskRestoreIdentity::observed(123, None, Some("test".to_owned()), None, None),
                    0,
                )],
            }),
        )
        .with_candidate("game-main");
        write_controller_journal_record(&journal_path, &record).unwrap();

        let outcome = restore_known_autotune_actions(input).unwrap();

        assert_eq!(outcome.status, AutotuneRestoreStatus::DryRun);
        assert_eq!(outcome.skipped_actions, 1);
        assert!(!read_controller_journal(&journal_path).unwrap().is_clean());
        fs::remove_dir_all(dir).ok();
    }
}

#[test]
fn default_rollback_registry_previews_and_restores_sysfs_token() {
    let dir = temp_dir("registry-sysfs-token");
    let target = dir.join("sysfs-knob");
    fs::write(&target, "changed").unwrap();

    let token = RollbackToken::SysfsRestore {
        path: target.clone(),
        original_value: "original".to_owned(),
    };
    let registry = default_autotune_rollback_registry();

    let preview = registry.preview_token(&token).unwrap();
    assert_eq!(preview.handler_id, "vm-knob-rollback");
    assert_eq!(preview.restore_path, target);
    assert_eq!(preview.affected_tasks, 1);
    assert!(preview.message.contains("rollback_kind=sysfs-restore"));

    let result = registry.restore_token(&token).unwrap();
    assert_eq!(result.handler_id, "vm-knob-rollback");
    assert_eq!(result.restored, 1);
    assert_eq!(result.errors, 0);
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");

    fs::remove_dir_all(dir).ok();
}

#[test]
fn sysfs_restore_token_restores_file_and_cleans_journal_and_writes_logs() {
    let dir = temp_dir("sysfs");
    let target = dir.join("sysfs-knob");
    fs::write(&target, "changed").unwrap();

    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    let audit_path = input.audit_path.clone().unwrap();
    let history_path = input.history_path.clone().unwrap();

    write_controller_journal_applied_with_metadata(
        &journal_path,
        crate::autotune::experiment::ExperimentId::try_new("experiment-1").unwrap(),
        crate::actions::ActionId::try_new("sysfs-restore:test").unwrap(),
        RollbackToken::SysfsRestore {
            path: target.clone(),
            original_value: "original".to_owned(),
        },
        ControllerJournalActionMetadata::default().with_worker_restore(false, None),
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Restored);
    assert_eq!(outcome.restored_actions, 1);
    assert!(outcome.messages.iter().any(|message| {
        message.contains("restored_items=1") && message.contains("skipped_items=0")
    }));
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    assert!(read_controller_journal(&journal_path).unwrap().is_clean());

    let audit = crate::audit::read_audit_tail(&audit_path, 10).unwrap();
    assert_eq!(audit.len(), 1);
    assert!(audit[0].success);
    assert_eq!(audit[0].command, "autotune emergency restore");

    let history = crate::autotune::history::read_autotune_history_events(&history_path).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].phase, ControllerPhase::Cooldown);
    assert_eq!(history[0].decision.decision, "restored");
    assert!(history[0].rollback_performed);

    fs::remove_dir_all(dir).ok();
}

#[test]
fn keeping_journal_restores_file_and_cleans_journal() {
    let dir = temp_dir("keeping-sysfs");
    let target = dir.join("sysfs-knob");
    fs::write(&target, "changed").unwrap();

    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    let record = ControllerJournalRecord::for_phase(
        ControllerJournalState::Keeping,
        crate::autotune::experiment::ExperimentId::try_new("experiment-live").unwrap(),
        crate::actions::ActionId::try_new("sysfs-restore:test").unwrap(),
        Some(RollbackToken::SysfsRestore {
            path: target.clone(),
            original_value: "original".to_owned(),
        }),
    )
    .with_restore_command("stutter autotune restore");
    let mut record = record;
    record.worker_managed = Some(false);
    write_controller_journal_record(&journal_path, &record).unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Restored);
    assert_eq!(outcome.restored_actions, 1);
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    assert!(read_controller_journal(&journal_path).unwrap().is_clean());
    fs::remove_dir_all(dir).ok();
}

#[test]
fn sysfs_restore_failure_keeps_journal_and_writes_fault_logs() {
    let dir = temp_dir("sysfs-failure");
    let missing_parent = dir.join("missing");
    let target = missing_parent.join("knob");

    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    let audit_path = input.audit_path.clone().unwrap();
    let history_path = input.history_path.clone().unwrap();

    write_controller_journal_applied(
        &journal_path,
        crate::autotune::experiment::ExperimentId::try_new("experiment-1").unwrap(),
        crate::actions::ActionId::try_new("sysfs-restore:test").unwrap(),
        RollbackToken::SysfsRestore {
            path: target.clone(),
            original_value: "original".to_owned(),
        },
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Faulted);
    assert_eq!(outcome.failed_actions, 1);
    assert!(!read_controller_journal(&journal_path).unwrap().is_clean());

    let audit = crate::audit::read_audit_tail(&audit_path, 10).unwrap();
    assert_eq!(audit.len(), 1);
    assert!(!audit[0].success);

    let history = crate::autotune::history::read_autotune_history_events(&history_path).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].phase, ControllerPhase::Faulted);
    assert_eq!(history[0].decision.decision, "EmergencyRestoreFault");
    assert!(!history[0].rollback_performed);

    fs::remove_dir_all(dir).ok();
}

/// A52-02: a worker answers a second request for a settled token without touching anything, so an acknowledged and
/// unproved restore is never sent again and never retired while the thread it names is there.
#[test]
fn an_acknowledged_and_unproved_worker_restore_is_neither_resent_nor_retired() {
    let dir = temp_dir("never-proved");
    let input = command_input_for_dir(&dir, false);
    let journal_path = input.journal_path.clone().unwrap();
    write_controller_journal_clean(&journal_path).unwrap();
    record_kept(
        &kept_ledger_path(&journal_path),
        KeptLedgerEntry {
            boot_id: stutter_core::boot::current_boot_id().ok(),
            experiment_id: ExperimentId::try_new("never-proved").unwrap(),
            action_id: ActionId::try_new("nice:set:1:targets:0").unwrap(),
            candidate: "kept".to_owned(),
            rollback_token: RollbackToken::NiceRestore {
                records: vec![crate::actions::model::NiceRestoreRecord {
                    tid: std::process::id().into(),
                    original_nice: 0,
                    identity: None,
                    applied_nice: None,
                    applied_at_ticks: None,
                }],
            },
            mode: Some(DaemonMode::ApplyLowRisk),
            safety_class: Some(SafetyClass::ReversibleLowRisk),
            worker_managed: Some(true),
            worker_plan_json: None,
            kept_unix_nanos: crate::audit::unix_nanos_now(),
            restore_acknowledged: true,
        },
    )
    .unwrap();

    let outcome = restore_known_autotune_actions(input).unwrap();

    assert_eq!(outcome.status, AutotuneRestoreStatus::Faulted);
    assert!(
        outcome
            .messages
            .iter()
            .any(|message| message.contains("never read back")),
        "{:?}",
        outcome.messages
    );
    let ledger = read_kept_ledger(&kept_ledger_path(&journal_path)).unwrap();
    assert_eq!(ledger.entries.len(), 1);
    fs::remove_dir_all(dir).ok();
}
