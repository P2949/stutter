//! What a physical fault record has to say for itself beyond its class and outcome: which production fence was
//! exercised and what was shown untouched. A record that cannot show it does not stand for its class. A probe of a copy
//! of the gate's scope is a policy test and says nothing about the whole authorization chain.

use serde_json::Value;

/// The fence name of the single-use ticket replay, as the campaign's own probe records it.
pub const TICKET_FENCE: &str = "ConsumeLaunchTicket";
/// The fence name of the wrong-target probe the campaign can run: a copy of the armed gate scope.
pub const POLICY_FENCE: &str = "ActionGateScopeCopy";
/// The fence of a wrong-target refusal by the live authorization path, which is the only one that stands for the class.
pub const LIVE_WRONG_TARGET_FENCE: &str = "ActionGateAuthorize";

/// Why a passed physical record of `class` cannot stand for it, or `Ok`.
pub(in crate::autotune::research) fn reconstructed(
    class: &str,
    record: &Value,
) -> Result<(), &'static str> {
    const WHY: &str = "FaultRecordDoesNotShowTheFault";
    let detail = &record["detail"];
    let fence = detail["fence"].as_str().unwrap_or_default();
    let yes = |name: &str| detail[name].as_bool() == Some(true);
    let shown = match class {
        "single_use_ticket_replay_refused" => {
            fence == TICKET_FENCE && detail["refusal"] == "AlreadyUsed" && yes("entries_unchanged")
        }
        "wrong_target_refused" => {
            if fence == POLICY_FENCE {
                return Err("FaultWrongTargetIsPolicyOnly");
            }
            fence == LIVE_WRONG_TARGET_FENCE
                && detail["refusal"] == "WrongTarget"
                && detail["target_pid"].is_u64()
                && detail["target_start_ticks"].is_u64()
                && yes("target_unchanged")
        }
        "other_process_intact_after_action" => {
            yes("same_process")
                && detail["actions_applied"].as_u64().is_some_and(|n| n > 0)
                && detail["before"].is_object()
                && detail["before"] == detail["after"]
                && worker_history_agrees(detail)
        }
        "launch_cancellation_bounded" => cancellation_bounded(detail),
        "focus_interruption_cancels_and_restores" => {
            detail["code"] == "DesktopInterrupted"
                && cancellation_bounded(detail)
                && history_settled(detail)
        }
        "worker_denial_restores_without_write" => {
            detail["refusal"]
                .as_str()
                .is_some_and(|code| !code.is_empty())
                && target_untouched(detail)
                && history_settled(detail)
        }
        "unresolved_launch_retains_ownership" => {
            yes("ownership_retained") && yes("relaunch_refused")
        }
        _ => true,
    };
    shown.then_some(()).ok_or(WHY)
}

/// A cancellation stands only for the bound the contract freezes, and for the time between the cancellation the driver
/// asked for and the settlement it proved, both as unix times; what the record reports about either is not read.
fn cancellation_bounded(detail: &Value) -> bool {
    let bound = super::records::CANCEL_BOUND_SECONDS;
    // The cancellation of a launched game: an idle process the campaign owns (marked by what it owned) is supporting
    // evidence of another class, and a record naming no attempt shows no launch.
    if detail.get("owned").is_some()
        || detail["slot"].as_u64().is_none()
        || detail["attempt"].as_u64().is_none()
    {
        return false;
    }
    let (Some(asked), Some(settled)) = (
        detail["asked_unix"].as_u64(),
        detail["settled_unix"].as_u64(),
    ) else {
        return false;
    };
    // The elapsed time is the campaign's own monotonic reading; the wall-clock stamps must agree with it.
    let monotonic_agrees = detail["elapsed_seconds"].as_u64() == settled.checked_sub(asked);
    monotonic_agrees
        && detail["settled"].as_bool() == Some(true)
        && detail["bound_seconds"]
            .as_u64()
            .is_none_or(|stated| stated == bound)
        && settled >= asked
        && settled - asked <= bound
}

/// The worker's own history, carried in the record as the campaign read it from the worker's archive, shows the bystander
/// was never the subject of a transaction and shows at least the applies the record says the game received.
fn worker_history_agrees(detail: &Value) -> bool {
    let (Some(pid), Some(ticks), Some(claimed), Some(history)) = (
        detail["bystander_pid"].as_u64(),
        detail["bystander_start_ticks"].as_u64(),
        detail["actions_applied"].as_u64(),
        detail["worker_history"].as_array(),
    ) else {
        return false;
    };
    let touched = history.iter().any(|entry| {
        entry["pid"].as_u64() == Some(pid) && entry["start_ticks"].as_u64() == Some(ticks)
    });
    let applied = history
        .iter()
        .filter(|entry| entry["event"] == "applied")
        .count() as u64;
    !touched && applied >= claimed
}

/// The worker's history, as the campaign read it, is not empty and ends with nothing outstanding: every transaction it names
/// is exactly prepared then restored, or prepared, applied and restored, each successful, of one process and one boot. A
/// count of events cannot tell a transaction prepared for one process from a restore of another, and an empty history shows
/// neither a denial nor a restoration.
fn history_settled(detail: &Value) -> bool {
    let Some(history) = detail["worker_history"].as_array() else {
        return false;
    };
    let mut transactions: Vec<&str> = history
        .iter()
        .filter_map(|entry| entry["transaction"].as_str())
        .collect();
    transactions.sort_unstable();
    transactions.dedup();
    // Every entry names its transaction and is a success, and there is at least one transaction.
    if transactions.is_empty()
        || history
            .iter()
            .any(|entry| entry["transaction"].as_str().is_none() || entry["success"] != true)
    {
        return false;
    }
    transactions.iter().all(|transaction| {
        let own: Vec<&Value> = history
            .iter()
            .filter(|entry| entry["transaction"].as_str() == Some(*transaction))
            .collect();
        let events: Vec<&str> = own
            .iter()
            .map(|entry| entry["event"].as_str().unwrap_or(""))
            .collect();
        (events == ["prepared", "restored"] || events == ["prepared", "applied", "restored"])
            && ["pid", "start_ticks", "boot_id", "action_id"]
                .iter()
                .all(|field| own.iter().all(|entry| entry[*field] == own[0][*field]))
    })
}

/// The worker's history shows no change applied to the target the record names.
fn target_untouched(detail: &Value) -> bool {
    let (Some(pid), Some(ticks), Some(history)) = (
        detail["target_pid"].as_u64(),
        detail["target_start_ticks"].as_u64(),
        detail["worker_history"].as_array(),
    ) else {
        return false;
    };
    !history.iter().any(|entry| {
        entry["event"] == "applied"
            && entry["pid"].as_u64() == Some(pid)
            && entry["start_ticks"].as_u64() == Some(ticks)
    })
}

#[cfg(test)]
pub(crate) fn passing_detail(class: &str) -> Value {
    use serde_json::json;
    match class {
        "single_use_ticket_replay_refused" => {
            json!({ "fence": TICKET_FENCE, "refusal": "AlreadyUsed", "entries_unchanged": true })
        }
        "wrong_target_refused" => {
            json!({ "fence": LIVE_WRONG_TARGET_FENCE, "refusal": "WrongTarget", "target_pid": 8,
            "target_start_ticks": 80, "target_unchanged": true })
        }
        "other_process_intact_after_action" => json!({
            "same_process": true, "actions_applied": 1, "bystander_pid": 7, "bystander_start_ticks": 70,
            "before": { "cpus_allowed": "0-3" }, "after": { "cpus_allowed": "0-3" },
            "worker_history": [{ "event": "applied", "pid": 5, "start_ticks": 50 }],
        }),
        "launch_cancellation_bounded" => {
            json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_005, "slot": 0, "attempt": 0,
                "elapsed_seconds": 5 })
        }
        "focus_interruption_cancels_and_restores" => {
            json!({ "code": "DesktopInterrupted", "settled": true,
            "asked_unix": 2_000, "settled_unix": 2_004, "slot": 0, "attempt": 0, "elapsed_seconds": 4,
            "worker_history": [
                { "event": "prepared", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" },
                { "event": "applied", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" },
                { "event": "restored", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" }] })
        }
        "worker_denial_restores_without_write" => {
            json!({ "refusal": "NotAutonomous", "target_pid": 9,
            "target_start_ticks": 90, "worker_history": [
                { "event": "prepared", "pid": 5, "start_ticks": 50, "transaction": "t1", "success": true, "boot_id": "b", "action_id": "a" },
                { "event": "restored", "pid": 5, "start_ticks": 50, "transaction": "t1", "success": true, "boot_id": "b", "action_id": "a" }] })
        }
        "unresolved_launch_retains_ownership" => {
            json!({ "ownership_retained": true, "relaunch_refused": true })
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_record_must_show_the_fence_and_what_stayed_untouched() {
        let record = |detail: Value| json!({ "detail": detail });
        for class in [
            "single_use_ticket_replay_refused",
            "wrong_target_refused",
            "other_process_intact_after_action",
            "launch_cancellation_bounded",
            "unresolved_launch_retains_ownership",
            "focus_interruption_cancels_and_restores",
            "worker_denial_restores_without_write",
        ] {
            assert_eq!(
                reconstructed(class, &record(passing_detail(class))),
                Ok(()),
                "{class}"
            );
            assert!(
                reconstructed(class, &record(Value::Null)).is_err(),
                "{class}"
            );
        }
        assert_eq!(
            reconstructed(
                "wrong_target_refused",
                &record(json!({ "fence": POLICY_FENCE, "target_unchanged": true }))
            ),
            Err("FaultWrongTargetIsPolicyOnly")
        );
        let slow = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_151 });
        assert!(reconstructed("launch_cancellation_bounded", &record(slow)).is_err());
        // Its own report of a short cancellation, or of a longer bound, is not what is read.
        let boasting = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_151,
            "cancel_seconds": 1, "bound_seconds": 150 });
        assert!(reconstructed("launch_cancellation_bounded", &record(boasting)).is_err());
        let loose = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_151, "bound_seconds": 200 });
        assert!(reconstructed("launch_cancellation_bounded", &record(loose)).is_err());
        let backwards = json!({ "settled": true, "asked_unix": 1_100, "settled_unix": 1_000 });
        assert!(reconstructed("launch_cancellation_bounded", &record(backwards)).is_err());
        // An idle process the campaign owned is not a launched game, whatever it settled in; a record naming no attempt shows
        // no launch; and the wall-clock stamps must agree with the monotonic elapsed time.
        let idle = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_005, "slot": 0, "attempt": 0,
            "elapsed_seconds": 5, "owned": "idle_process" });
        assert!(reconstructed("launch_cancellation_bounded", &record(idle)).is_err());
        let unlaunched = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_005, "elapsed_seconds": 5 });
        assert!(reconstructed("launch_cancellation_bounded", &record(unlaunched)).is_err());
        let skewed = json!({ "settled": true, "asked_unix": 1_000, "settled_unix": 1_005, "slot": 0, "attempt": 0,
            "elapsed_seconds": 1 });
        assert!(reconstructed("launch_cancellation_bounded", &record(skewed)).is_err());
        // A restore that balances the count but belongs to another transaction or process is not a restoration, and no
        // history shows neither a denial nor a restoration.
        let entry = |event: &str, tx: &str, pid: u64| {
            json!({ "event": event, "pid": pid, "start_ticks": 50, "transaction": tx, "success": true,
                "boot_id": "b", "action_id": "a" })
        };
        let mut swapped = passing_detail("worker_denial_restores_without_write");
        swapped["worker_history"] = json!([
            entry("prepared", "t1", 5),
            entry("prepared", "t2", 5),
            entry("restored", "t1", 5),
            entry("restored", "t1", 5)
        ]);
        assert!(reconstructed("worker_denial_restores_without_write", &record(swapped)).is_err());
        let mut foreign = passing_detail("worker_denial_restores_without_write");
        foreign["worker_history"] = json!([entry("prepared", "t1", 5), entry("restored", "t1", 6)]);
        assert!(reconstructed("worker_denial_restores_without_write", &record(foreign)).is_err());
        for class in [
            "worker_denial_restores_without_write",
            "focus_interruption_cancels_and_restores",
        ] {
            let mut empty = passing_detail(class);
            empty["worker_history"] = json!([]);
            assert!(reconstructed(class, &record(empty)).is_err(), "{class}");
        }
        // A wrong-target refusal needs the live path's fence and refusal, not any name.
        let named = json!({ "fence": "Operator", "target_unchanged": true });
        assert!(reconstructed("wrong_target_refused", &record(named)).is_err());
        // A bystander the worker's history names, or too few applies in it, is refused.
        let mut touched = passing_detail("other_process_intact_after_action");
        touched["worker_history"] = json!([{ "event": "applied", "pid": 7, "start_ticks": 70 }]);
        assert!(reconstructed("other_process_intact_after_action", &record(touched)).is_err());
        let mut few = passing_detail("other_process_intact_after_action");
        few["worker_history"] = json!([]);
        assert!(reconstructed("other_process_intact_after_action", &record(few)).is_err());
        let moved = json!({ "same_process": true, "actions_applied": 1,
            "before": { "cpus_allowed": "0-3" }, "after": { "cpus_allowed": "0" } });
        assert!(reconstructed("other_process_intact_after_action", &record(moved)).is_err());
    }
}
