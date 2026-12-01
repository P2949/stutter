//! What a physical fault record has to say for itself beyond its class and outcome: which production fence was
//! exercised and what was shown untouched. A record that cannot show it does not stand for its class. A probe of a copy
//! of the gate's scope is a policy test and says nothing about the whole authorization chain.

use serde_json::Value;

/// The fence name of the single-use ticket replay, as the campaign's own probe records it.
pub const TICKET_FENCE: &str = "ConsumeLaunchTicket";
/// The fence name of the wrong-target probe the campaign can run: a copy of the armed gate scope.
pub const POLICY_FENCE: &str = "ActionGateScopeCopy";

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
            !fence.is_empty() && yes("target_unchanged")
        }
        "other_process_intact_after_action" => {
            yes("same_process")
                && detail["actions_applied"].as_u64().is_some_and(|n| n > 0)
                && detail["before"].is_object()
                && detail["before"] == detail["after"]
        }
        "launch_cancellation_bounded" => {
            yes("settled")
                && detail["cancel_seconds"]
                    .as_u64()
                    .zip(detail["bound_seconds"].as_u64())
                    .is_some_and(|(took, bound)| took <= bound)
        }
        "unresolved_launch_retains_ownership" => {
            yes("ownership_retained") && yes("relaunch_refused")
        }
        _ => true,
    };
    shown.then_some(()).ok_or(WHY)
}

#[cfg(test)]
pub(crate) fn passing_detail(class: &str) -> Value {
    use serde_json::json;
    match class {
        "single_use_ticket_replay_refused" => {
            json!({ "fence": TICKET_FENCE, "refusal": "AlreadyUsed", "entries_unchanged": true })
        }
        "wrong_target_refused" => json!({ "fence": "Operator", "target_unchanged": true }),
        "other_process_intact_after_action" => json!({
            "same_process": true, "actions_applied": 1, "bystander_pid": 7, "bystander_start_ticks": 70,
            "before": { "cpus_allowed": "0-3" }, "after": { "cpus_allowed": "0-3" },
        }),
        "launch_cancellation_bounded" => {
            json!({ "settled": true, "cancel_seconds": 5, "bound_seconds": 150 })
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
        let slow = json!({ "settled": true, "cancel_seconds": 151, "bound_seconds": 150 });
        assert!(reconstructed("launch_cancellation_bounded", &record(slow)).is_err());
        let moved = json!({ "same_process": true, "actions_applied": 1,
            "before": { "cpus_allowed": "0-3" }, "after": { "cpus_allowed": "0" } });
        assert!(reconstructed("other_process_intact_after_action", &record(moved)).is_err());
    }
}
