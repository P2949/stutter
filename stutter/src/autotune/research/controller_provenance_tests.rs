use serde_json::{Value, json};

use super::*;

fn processes() -> Vec<AttemptProcess> {
    (0..2)
        .map(|slot| AttemptProcess {
            slot,
            pid: stutter_core::ids::Pid::new(100 + slot),
            start_ticks: 50 + u64::from(slot),
            uid: 1000,
            started_unix: 1_000,
            completed_unix: 2_200,
        })
        .collect()
}

fn receipt(slot: u32) -> Value {
    json!({ "transaction": format!("exp-{slot}"), "pid": 100 + slot, "start_ticks": 50 + slot })
}

fn record(slot: u32) -> Value {
    json!({
        "boot_id": "b", "schema_version": 1, "state": "reverted",
        "experiment_id": format!("exp-{slot}"),
        "action_id": "cpu-affinity-profile:game-main",
        "target_identity": format!("pid:{}:starttime:{}:active_tasks:12", 100 + slot, 50 + slot),
        "verify_result": "rollback_verified",
        "rollback_token": { "kind": "cpu-affinity-restore-file", "restore_path": "/x/restore.json", "affected_tasks": 12 },
        "phase_started_unix_nanos": 1_100_000_000_000u64, "updated_unix_nanos": 1_150_000_000_000u64,
    })
}

/// The states the journal writes before each transaction's first record here: applying, then measuring.
fn with_earlier_states(records: &[Value]) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    let mut all = Vec::new();
    for record in records {
        if seen.insert(record["experiment_id"].to_string()) {
            for state in ["applying", "measuring"] {
                let mut earlier = record.clone();
                earlier["state"] = state.into();
                // Written no later than the end, whatever a test does to the phase stamp.
                let started = record["phase_started_unix_nanos"].as_u64();
                let ended = record["updated_unix_nanos"].as_u64();
                earlier["updated_unix_nanos"] = started.min(ended).unwrap_or_default().into();
                all.push(earlier);
            }
        }
        all.push(record.clone());
    }
    all
}

fn check(edit: impl FnOnce(&mut Vec<Value>)) -> Result<(), &'static str> {
    let mut records: Vec<Value> = (0..2).map(record).collect();
    edit(&mut records);
    let records = with_earlier_states(&records);
    let receipts = Value::Array((0..2).map(receipt).collect());
    verify(
        &serde_json::to_vec(&records).unwrap(),
        ResearchAction::CpuAffinityProfile,
        &receipts,
        &processes(),
    )
}

#[test]
fn every_receipt_needs_the_controllers_own_corroborating_record_and_no_record_goes_unaccounted() {
    assert_eq!(check(|_| {}), Ok(()));
    let refused = |edit: &dyn Fn(&mut Vec<Value>), why: &'static str| {
        assert_eq!(check(|records| edit(records)), Err(why));
    };
    refused(
        &|r| {
            r.pop();
        },
        "ControllerJournalDoesNotMatchReceipts",
    );
    // Nothing may follow a verified end.
    refused(
        &|r| r.push(record(0)),
        "ControllerJournalHistoryInconsistent",
    );
    refused(
        &|r| r[1] = record(0),
        "ControllerJournalDoesNotMatchReceipts",
    );
    refused(
        &|r| r[0]["experiment_id"] = "exp-9".into(),
        "ControllerJournalDoesNotMatchReceipts",
    );
    refused(
        &|r| r[0]["action_id"] = "cgroup:place:x".into(),
        "ControllerJournalForAnotherAction",
    );
    refused(
        &|r| r[0]["target_identity"] = "pid:999:starttime:1".into(),
        "ControllerJournalForAnotherProcess",
    );
    // A prefix of the pid is not the pid.
    refused(
        &|r| r[0]["target_identity"] = "pid:1000:starttime:50".into(),
        "ControllerJournalForAnotherProcess",
    );
    refused(
        &|r| r[0]["state"] = "keeping".into(),
        "ControllerJournalNotRestored",
    );
    refused(
        &|r| r[0]["verify_result"] = "rollback_failed".into(),
        "ControllerJournalNotRestored",
    );
    refused(
        &|r| {
            r[0].as_object_mut().unwrap().remove("rollback_token");
        },
        "ControllerJournalNotRestored",
    );
    refused(
        &|r| r[0]["fault_reason"] = "restore failed".into(),
        "ControllerJournalNotRestored",
    );
    refused(
        &|r| {
            r[0].as_object_mut().unwrap().remove("updated_unix_nanos");
        },
        "ControllerJournalNotRestored",
    );
    refused(
        &|r| r[0]["updated_unix_nanos"] = 9_000_000_000_000u64.into(),
        "ControllerJournalOutsideTheAttempt",
    );
    refused(
        &|r| r[0]["phase_started_unix_nanos"] = 1_000u64.into(),
        "ControllerJournalOutsideTheAttempt",
    );
    refused(
        &|r| r[0]["phase_started_unix_nanos"] = 1_900_000_000_000u64.into(),
        "ControllerJournalOutsideTheAttempt",
    );
    assert_eq!(
        verify(
            b"{",
            ResearchAction::CpuAffinityProfile,
            &json!([]),
            &processes()
        ),
        Err("ControllerJournalUnreadable")
    );
}

#[test]
fn the_whole_history_of_a_transaction_is_one_action_process_and_token_with_no_fault() {
    // The states written between measuring and the end, as the journal writes them.
    let earlier = |state: &str, at: u64| {
        let mut one = record(0);
        one["state"] = state.into();
        one["updated_unix_nanos"] = at.into();
        one.as_object_mut().unwrap().remove("verify_result");
        one
    };
    let history = |edit: &dyn Fn(&mut Vec<Value>)| {
        check(|records| {
            let mut all = vec![
                earlier("keeping", 1_110_000_000_000),
                earlier("reverting", 1_120_000_000_000),
            ];
            edit(&mut all);
            all.append(records);
            *records = all;
        })
    };
    assert_eq!(history(&|_| {}), Ok(()));
    for edit in [
        (|all: &mut Vec<Value>| all[0]["action_id"] = "cgroup:place:x".into())
            as fn(&mut Vec<Value>),
        |all| all[1]["target_identity"] = "pid:7:starttime:7".into(),
        |all| all[1]["rollback_token"]["restore_path"] = "/x/other.json".into(),
        |all| all.swap(0, 1),
        // Forward in time but backwards in the transaction: keeping, then applying again.
        |all| all[1]["state"] = "applying".into(),
    ] {
        assert_eq!(history(&edit), Err("ControllerJournalHistoryInconsistent"));
    }
    assert_eq!(
        history(&|all| all[1]["fault_reason"] = "boom".into()),
        Err("ControllerJournalNotRestored")
    );
}

#[test]
fn a_history_without_its_applying_and_measuring_states_is_not_an_experiment() {
    let receipts = Value::Array((0..2).map(receipt).collect());
    let verdict = |records: &[Value]| {
        verify(
            &serde_json::to_vec(records).unwrap(),
            ResearchAction::CpuAffinityProfile,
            &receipts,
            &processes(),
        )
    };
    // Only the verified ends, as the archive once kept them.
    let ends: Vec<Value> = (0..2).map(record).collect();
    assert_eq!(verdict(&ends), Err("ControllerJournalHistoryIncomplete"));
    let whole = with_earlier_states(&ends);
    assert_eq!(verdict(&whole), Ok(()));
    for missing in ["applying", "measuring"] {
        let partial: Vec<Value> = whole
            .iter()
            .filter(|record| record["state"] != missing)
            .cloned()
            .collect();
        assert_eq!(verdict(&partial), Err("ControllerJournalHistoryIncomplete"));
    }
}
