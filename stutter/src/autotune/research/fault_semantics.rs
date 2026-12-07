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
        "launch_cancellation_bounded" => cancellation_bounded(class, detail),
        "focus_interruption_cancels_and_restores" => {
            detail["code"] == "DesktopInterrupted"
                && cancellation_bounded(class, detail)
                && history_settled(detail)
        }
        "worker_denial_restores_without_write" => {
            planned_binding(class, detail)
                && detail["refusal_code"].as_str().is_some_and(|code| {
                    crate::daemon::privilege::RESEARCH_PREWRITE_REFUSALS.contains(&code)
                })
                && worker_refusal_observed(detail)
                && target_untouched(detail)
                && history_settled(detail)
        }
        "unresolved_launch_retains_ownership" => {
            planned_binding(class, detail)
                && detail["event"] == "LaunchUnresolvedRelaunchRefused"
                && detail["refusal_code"] == "UnsafeToResume"
                && detail["journal_sealed_before"].is_u64()
                && detail["observed_unix_ns"]
                    .as_u64()
                    .is_some_and(|time| time > 0)
                && detail["launch_request_sha256"]
                    .as_str()
                    .is_some_and(is_sha256)
        }
        _ => true,
    };
    shown.then_some(()).ok_or(WHY)
}

/// A cancellation stands only for the bound the contract freezes, and for the time between the cancellation the driver
/// asked for and the settlement it proved, both as unix times; what the record reports about either is not read.
fn cancellation_bounded(class: &str, detail: &Value) -> bool {
    let bound = super::records::CANCEL_BOUND_SECONDS;
    // The cancellation of a launched game: an idle process the campaign owns (marked by what it owned) is supporting
    // evidence of another class, and a record naming no attempt shows no launch.
    if detail.get("owned").is_some() || !planned_binding(class, detail) {
        return false;
    }
    let (Some(asked_ns), Some(settled_ns), Some(elapsed_ns)) = (
        detail["asked_unix_ns"].as_u64(),
        detail["settled_unix_ns"].as_u64(),
        detail["elapsed_ns"].as_u64(),
    ) else {
        return false;
    };
    let bound_ns = bound.saturating_mul(1_000_000_000);
    detail["launch_request_sha256"]
        .as_str()
        .is_some_and(is_sha256)
        && detail["elapsed_seconds"].as_u64() == Some(elapsed_ns / 1_000_000_000)
        && detail["asked_unix"].as_u64() == Some(asked_ns / 1_000_000_000)
        && detail["settled_unix"].as_u64() == Some(settled_ns / 1_000_000_000)
        && detail["settled"].as_bool() == Some(true)
        && settled_ns >= asked_ns
        && settled_ns - asked_ns <= bound_ns
        && elapsed_ns <= bound_ns
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn planned_binding(class: &str, detail: &Value) -> bool {
    let planned = &detail["planned"];
    planned["case_id"] == class
        && [
            "study_sha256",
            "funnel_study_sha256",
            "context_sha256",
            "source_sha256",
            "policy_sha256",
            "tool_identity_sha256",
            "intent_sha256",
        ]
        .iter()
        .all(|key| planned[*key].as_str().is_some_and(is_sha256))
        && planned["arm"].as_str().is_some_and(|arm| !arm.is_empty())
        && planned["slot_index"].as_u64().is_some()
        && planned["try"].as_u64().is_some_and(|attempt| attempt <= 2)
        && planned["build_id"].as_u64().is_some_and(|build| build > 0)
        && planned["boot_id"]
            .as_str()
            .is_some_and(stutter_core::boot::valid_boot_id)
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
    let transactions_iter = history
        .iter()
        .filter(|entry| entry["event"] != "request_refused");
    let mut transactions: Vec<&str> = transactions_iter
        .clone()
        .filter_map(|entry| entry["transaction"].as_str())
        .collect();
    transactions.sort_unstable();
    transactions.dedup();
    // Every entry names its transaction and is a success, and there is at least one transaction.
    if transactions.is_empty()
        || transactions_iter
            .clone()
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

/// A denial stands only when the worker archive contains its exact typed request and error response, hashed by the
/// worker, for the named target and current boot.
fn worker_refusal_observed(detail: &Value) -> bool {
    let (Some(history), Some(pid), Some(ticks), Some(code)) = (
        detail["worker_history"].as_array(),
        detail["target_pid"].as_u64(),
        detail["target_start_ticks"].as_u64(),
        detail["refusal_code"].as_str(),
    ) else {
        return false;
    };
    let (Some(request_hash), Some(response_hash)) = (
        detail["request_sha256"].as_str(),
        detail["response_sha256"].as_str(),
    ) else {
        return false;
    };
    if !is_sha256(request_hash) || !is_sha256(response_hash) {
        return false;
    }
    let Some(refusal) = history.iter().find(|entry| {
        let request = &entry["request"];
        let response = &entry["response"];
        let (Ok(request_bytes), Ok(response_bytes)) =
            (serde_json::to_vec(request), serde_json::to_vec(response))
        else {
            return false;
        };
        entry["event"] == "request_refused"
            && entry["success"] == false
            && entry["transaction"].as_str() == Some(request_hash)
            && entry["request_sha256"].as_str() == Some(request_hash)
            && entry["response_sha256"].as_str() == Some(response_hash)
            && entry["refusal_code"].as_str() == Some(code)
            && stutter_core::hash::sha256_hex(&request_bytes) == request_hash
            && stutter_core::hash::sha256_hex(&response_bytes) == response_hash
            && entry["pid"].as_u64() == Some(pid)
            && entry["start_ticks"].as_u64() == Some(ticks)
            && entry["boot_id"] == detail["planned"]["boot_id"]
            && request["request"] == "apply_prepared"
            && request["plan"]["descriptor"]["action_id"] == entry["action_id"]
            && response["status"] == "error"
            && response["reason_code"] == code
    }) else {
        return false;
    };
    let (Some(refusal_seq), Some(action_id)) =
        (refusal["seq"].as_u64(), refusal["action_id"].as_str())
    else {
        return false;
    };
    let mut transactions: Vec<&str> = history
        .iter()
        .filter(|entry| entry["event"] != "request_refused")
        .filter_map(|entry| entry["transaction"].as_str())
        .collect();
    transactions.sort_unstable();
    transactions.dedup();
    transactions.iter().any(|transaction| {
        let own: Vec<&Value> = history
            .iter()
            .filter(|entry| entry["transaction"].as_str() == Some(*transaction))
            .collect();
        let events: Vec<&str> = own
            .iter()
            .map(|entry| entry["event"].as_str().unwrap_or(""))
            .collect();
        (events == ["prepared", "restored"] || events == ["prepared", "applied", "restored"])
            && own.iter().all(|entry| {
                entry["success"] == true
                    && entry["pid"].as_u64() == Some(pid)
                    && entry["start_ticks"].as_u64() == Some(ticks)
                    && entry["boot_id"] == refusal["boot_id"]
                    && entry["action_id"].as_str() == Some(action_id)
            })
            && own
                .last()
                .and_then(|entry| entry["seq"].as_u64())
                .is_some_and(|restored_seq| restored_seq < refusal_seq)
    })
}

/// The worker's history shows the denied request itself never reached its apply phase.
fn target_untouched(detail: &Value) -> bool {
    let (Some(pid), Some(ticks), Some(history)) = (
        detail["target_pid"].as_u64(),
        detail["target_start_ticks"].as_u64(),
        detail["worker_history"].as_array(),
    ) else {
        return false;
    };
    let Some(request_hash) = detail["request_sha256"].as_str() else {
        return false;
    };
    let Some(refusal_seq) = history
        .iter()
        .find(|entry| {
            entry["event"] == "request_refused" && entry["request_sha256"] == request_hash
        })
        .and_then(|entry| entry["seq"].as_u64())
    else {
        return false;
    };
    !history.iter().any(|entry| {
        entry["event"] == "applied"
            && entry["pid"].as_u64() == Some(pid)
            && entry["start_ticks"].as_u64() == Some(ticks)
            && entry["transaction"].as_str() == Some(request_hash)
            && entry["seq"].as_u64().is_some_and(|seq| seq > refusal_seq)
    })
}

#[cfg(test)]
pub(crate) fn passing_detail(class: &str) -> Value {
    use serde_json::json;
    let planned = |class: &str| {
        json!({
            "case_id": class,
            "study_sha256": "a".repeat(64),
        "funnel_study_sha256": "a".repeat(64),
            "context_sha256": "b".repeat(64),
            "slot_index": 0,
            "try": 0,
            "arm": "GE",
            "build_id": 1,
            "tool_identity_sha256": "e".repeat(64),
            "intent_sha256": "f".repeat(64),
            "boot_id": "00000000-0000-0000-0000-000000000001",
            "source_sha256": "c".repeat(64),
            "policy_sha256": "d".repeat(64)
        })
    };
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
            json!({ "planned": planned(class), "launch_request_sha256": "e".repeat(64),
                "settled": true, "asked_unix": 1_000, "settled_unix": 1_005,
                "asked_unix_ns": 1_000_000_000_000u64, "settled_unix_ns": 1_005_000_000_000u64,
                "elapsed_seconds": 5, "elapsed_ns": 5_000_000_000u64 })
        }
        "focus_interruption_cancels_and_restores" => {
            json!({ "planned": planned(class), "launch_request_sha256": "e".repeat(64),
            "code": "DesktopInterrupted", "settled": true,
            "asked_unix": 2_000, "settled_unix": 2_004,
            "asked_unix_ns": 2_000_000_000_000u64, "settled_unix_ns": 2_004_000_000_000u64,
            "elapsed_seconds": 4, "elapsed_ns": 4_000_000_000u64,
            "worker_history": [
                { "event": "prepared", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" },
                { "event": "applied", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" },
                { "event": "restored", "pid": 5, "start_ticks": 50, "transaction": "t2", "success": true, "boot_id": "b", "action_id": "a" }] })
        }
        "worker_denial_restores_without_write" => {
            let request = json!({ "request": "apply_prepared", "plan": { "descriptor": { "action_id": "a" } } });
            let response = json!({ "status": "error", "reason_code": "system_wide_operation_not_allowlisted" });
            let request_sha256 =
                stutter_core::hash::sha256_hex(&serde_json::to_vec(&request).unwrap());
            let response_sha256 =
                stutter_core::hash::sha256_hex(&serde_json::to_vec(&response).unwrap());
            json!({ "planned": planned(class),
            "refusal_code": "system_wide_operation_not_allowlisted", "target_pid": 9,
            "target_start_ticks": 90, "request_sha256": request_sha256, "response_sha256": response_sha256,
            "worker_history": [
                { "event": "prepared", "seq": 1, "pid": 9, "start_ticks": 90, "transaction": "t1", "success": true, "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a" },
                { "event": "restored", "seq": 2, "pid": 9, "start_ticks": 90, "transaction": "t1", "success": true, "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a" },
                { "event": "request_refused", "seq": 3, "pid": 9, "start_ticks": 90, "transaction": request_sha256,
                  "success": false, "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a",
                  "request": request, "response": response, "request_sha256": request_sha256,
                  "response_sha256": response_sha256, "refusal_code": "system_wide_operation_not_allowlisted" }] })
        }
        "unresolved_launch_retains_ownership" => {
            json!({ "planned": planned(class),
                "event": "LaunchUnresolvedRelaunchRefused",
                "refusal_code": "UnsafeToResume",
                "journal_sealed_before": 0u64,
                "observed_unix_ns": 1_000u64,
                "launch_request_sha256": "e".repeat(64) })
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
            if class == "worker_denial_restores_without_write" {
                let mut unbound = passing_detail(class);
                unbound.as_object_mut().unwrap().remove("planned");
                assert!(reconstructed(class, &record(unbound)).is_err());
            }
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
        let mut no_prior_restore = passing_detail("worker_denial_restores_without_write");
        no_prior_restore["worker_history"] = json!([no_prior_restore["worker_history"][2].clone()]);
        assert!(
            reconstructed(
                "worker_denial_restores_without_write",
                &record(no_prior_restore)
            )
            .is_err()
        );
        let mut applied_after_refusal = passing_detail("worker_denial_restores_without_write");
        applied_after_refusal["worker_history"]
            .as_array_mut()
            .unwrap()
            .extend([
                json!({ "event": "prepared", "seq": 4, "pid": 9, "start_ticks": 90,
                    "transaction": "later", "success": true,
                    "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a" }),
                json!({ "event": "applied", "seq": 5, "pid": 9, "start_ticks": 90,
                    "transaction": "later", "success": true,
                    "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a" }),
                json!({ "event": "restored", "seq": 6, "pid": 9, "start_ticks": 90,
                    "transaction": "later", "success": true,
                    "boot_id": "00000000-0000-0000-0000-000000000001", "action_id": "a" }),
            ]);
        assert!(
            reconstructed(
                "worker_denial_restores_without_write",
                &record(applied_after_refusal)
            )
            .is_ok()
        );
        let mut arbitrary_refusal = passing_detail("worker_denial_restores_without_write");
        arbitrary_refusal["refusal_code"] = json!("NotAutonomous");
        assert!(
            reconstructed(
                "worker_denial_restores_without_write",
                &record(arbitrary_refusal)
            )
            .is_err()
        );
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
