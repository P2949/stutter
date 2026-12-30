use std::path::PathBuf;

use super::manual_command::*;
use crate::actions::*;
mod executors;
mod orchestration;
mod support;

#[test]
fn manual_commands_cover_non_cpu_affinity_tokens() {
    let nice = manual_restore_command_for_token(&RollbackToken::NiceRestore {
        records: vec![NiceRestoreRecord::new(
            TaskRestoreIdentity::observed(7, None, Some("test".to_owned()), None, None),
            3,
        )],
    });
    assert_eq!(nice, "sudo renice -n 3 -p 7");

    let sysfs = manual_restore_command_for_token(&RollbackToken::SysfsRestore {
        path: PathBuf::from("/tmp/example knob"),
        original_value: "auto".to_owned(),
    });
    assert!(sysfs.contains("'/tmp/example knob'"));
    assert!(sysfs.contains("auto"));
}

#[test]
fn action_id_helpers_extract_kind_and_candidate_name() {
    assert_eq!(
        action_kind_from_action_id("cpu-affinity-profile:game-main"),
        "cpu_affinity_profile"
    );
    assert_eq!(
        candidate_name_from_action_id("cpu-affinity-profile:game-main"),
        Some("game-main".to_owned())
    );
    assert_eq!(candidate_name_from_action_id("sysfs-restore"), None);
    assert_eq!(ActionId::new("test".to_owned()).as_str(), "test");
}

#[test]
fn legacy_restore_records_with_unknown_worker_provenance_fail_closed() {
    let mut journal = crate::autotune::controller_journal::ControllerJournalRecord::applied(
        crate::autotune::experiment::ExperimentId::try_new("legacy").unwrap(),
        ActionId::try_new("nice:set:1:targets:0").unwrap(),
        RollbackToken::NiceRestore {
            records: Vec::new(),
        },
    )
    .with_mode(crate::daemon::policy::DaemonMode::ApplyLowRisk);
    assert!(super::journal_record_is_worker_managed(&journal));

    journal.worker_managed = Some(false);
    assert!(!super::journal_record_is_worker_managed(&journal));

    let entry = crate::autotune::kept_ledger::KeptLedgerEntry {
        boot_id: None,
        experiment_id: crate::autotune::experiment::ExperimentId::try_new("legacy").unwrap(),
        action_id: ActionId::try_new("nice:set:1:targets:0").unwrap(),
        candidate: "legacy".to_owned(),
        rollback_token: RollbackToken::NiceRestore {
            records: Vec::new(),
        },
        mode: Some(crate::daemon::policy::DaemonMode::ApplyLowRisk),
        safety_class: None,
        worker_managed: None,
        worker_plan_json: None,
        kept_unix_nanos: 0,
        restore_acknowledged: false,
    };
    assert!(super::kept::kept_entry_is_worker_managed(&entry));
}

#[test]
fn legacy_journal_and_kept_ledger_json_load_with_unknown_worker_provenance() {
    let journal = crate::autotune::controller_journal::ControllerJournalRecord::applied(
        crate::autotune::experiment::ExperimentId::try_new("legacy-json").unwrap(),
        ActionId::try_new("nice:set:1:targets:0").unwrap(),
        RollbackToken::NiceRestore {
            records: Vec::new(),
        },
    );
    let mut journal_json = serde_json::to_value(&journal).unwrap();
    journal_json
        .as_object_mut()
        .unwrap()
        .remove("worker_managed");
    journal_json
        .as_object_mut()
        .unwrap()
        .remove("worker_plan_json");
    let journal: crate::autotune::controller_journal::ControllerJournalRecord =
        serde_json::from_value(journal_json).unwrap();
    assert_eq!(journal.worker_managed, None);
    assert!(super::journal_record_is_worker_managed(&journal));

    let entry = crate::autotune::kept_ledger::KeptLedgerEntry {
        boot_id: None,
        experiment_id: crate::autotune::experiment::ExperimentId::try_new("legacy-json").unwrap(),
        action_id: ActionId::try_new("nice:set:1:targets:0").unwrap(),
        candidate: "legacy".to_owned(),
        rollback_token: RollbackToken::NiceRestore {
            records: Vec::new(),
        },
        mode: None,
        safety_class: None,
        worker_managed: None,
        worker_plan_json: None,
        kept_unix_nanos: 0,
        restore_acknowledged: false,
    };
    let mut entry_json = serde_json::to_value(&entry).unwrap();
    entry_json.as_object_mut().unwrap().remove("worker_managed");
    entry_json
        .as_object_mut()
        .unwrap()
        .remove("worker_plan_json");
    let entry: crate::autotune::kept_ledger::KeptLedgerEntry =
        serde_json::from_value(entry_json).unwrap();
    assert_eq!(entry.worker_managed, None);
    assert!(super::kept::kept_entry_is_worker_managed(&entry));
}

#[test]
fn worker_emergency_restore_routes_candidate_and_token_through_rollback() {
    let candidate = crate::autotune::planning::candidate::CandidateAction::fake(
        ActionId::try_new("emergency-worker-rollback").unwrap(),
        SafetyClass::ReversibleLowRisk,
    );
    let expected_action = candidate.action_id();
    let token = RollbackToken::NiceRestore {
        records: Vec::new(),
    };
    let summary = super::helpers::restore_worker_issued_token_with(
        candidate,
        &token,
        |candidate, actual_token| {
            assert_eq!(candidate.action_id(), expected_action);
            assert_eq!(actual_token, token);
            Ok(crate::daemon::privilege::RollbackResult { affected_tasks: 3 })
        },
    )
    .unwrap();

    assert_eq!(summary.rollback_kind, "nice-restore");
    assert_eq!(summary.restored_items, 3);
}
