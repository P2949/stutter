//! Which of an action study's scheduled attempts the action was actually applied on. An action study
//! compares attempts treated Off with attempts treated On over one Proton build, and eight completed
//! runs are not four valid treatment pairs unless the action was applied on every attempt treated
//! On. Each restoration receipt names the process the action ran against; this joins those receipts
//! to the sealed native completions (which name each attempt's game process) and to the study's
//! scheduled treatments. A receipt that belongs to no completed On attempt is an integrity failure;
//! an On attempt with no receipt means the comparison is of the controller's policy (intention to
//! treat), not of an applied action, and the two are never reported as the same experiment.

use super::{Treatment, child_verify::AttemptProcess};

/// The record an action study leaves when it ran and the controller never applied the action.
pub const ABSTENTION_RECORD: &str = "action-abstention.json";

/// What the receipts say of the On attempts that completed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Coverage {
    /// Completed attempts the schedule treated On.
    pub on_completed: u32,
    /// Of those, the attempts that carry at least one receipt for an applied action.
    pub on_applied: u32,
}

impl Coverage {
    /// Every completed On attempt (and at least one) had the action applied and restored: a
    /// comparison of an applied action.
    pub fn applied_on_every_treated_attempt(&self) -> bool {
        self.on_completed > 0 && self.on_applied == self.on_completed
    }
}

/// Join receipts to the study's completed attempts. `treatments` is the schedule by attempt slot.
pub fn attribute(
    receipts: &serde_json::Value,
    processes: &[AttemptProcess],
    treatments: &[Treatment],
) -> Result<Coverage, &'static str> {
    let is_on = |slot: u32| treatments.get(slot as usize) == Some(&Treatment::On);
    let mut applied = std::collections::BTreeSet::new();
    for item in receipts.as_array().map_or(&[][..], Vec::as_slice) {
        let process = processes.iter().find(|process| {
            item["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && item["start_ticks"].as_u64() == Some(process.start_ticks)
                && item["uid"].as_u64() == Some(u64::from(process.uid))
        });
        let Some(process) = process else {
            return Err("ReceiptForNoCompletedAttempt");
        };
        if !is_on(process.slot) {
            return Err("ReceiptOnAnUntreatedAttempt");
        }
        applied.insert(process.slot);
    }
    let on_completed = processes
        .iter()
        .filter(|process| is_on(process.slot))
        .count();
    Ok(Coverage {
        on_completed: u32::try_from(on_completed).unwrap_or(u32::MAX),
        on_applied: u32::try_from(applied.len()).unwrap_or(u32::MAX),
    })
}

#[cfg(test)]
#[path = "action_coverage_tests.rs"]
mod tests;

/// The gate's durable account of what it applied during a study it was armed for, written whatever the study's result.
pub const MUTATION_LEDGER: &str = "mutation-ledger.json";

/// What became of the action in one study, from its durable records. The absence of a receipt proves nothing by itself:
/// an apply can happen and never be sealed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Settlement {
    /// No attempt was ever started.
    NeverStarted,
    /// The gate recorded that it applied nothing and left nothing outstanding.
    NoMutation,
    /// Every applied action has a receipt showing the state before it was restored.
    Settled,
    /// Nothing proves either.
    Unknown,
}

/// Classify a study from the gate's ledger, whether its receipts replay as restored, and whether any attempt started.
pub fn settlement(
    ledger: Option<&serde_json::Value>,
    receipts: Option<&serde_json::Value>,
    receipts_restored: bool,
    any_attempt_started: bool,
) -> Settlement {
    let count = |field: &str| ledger.and_then(|ledger| ledger[field].as_u64());
    // The gate's own account and the worker's readback must both say nothing is left: a token count that is not zero,
    // or was never read, leaves the study unknown.
    let clean = ledger
        .is_some_and(|ledger| ledger["clean"] == true && ledger["tokens"].as_u64() == Some(0));
    match (receipts, count("receipts"), count("settled")) {
        (None, Some(0), Some(0)) if clean => Settlement::NoMutation,
        (Some(items), Some(recorded), _)
            if clean
                && receipts_restored
                && items
                    .as_array()
                    .is_some_and(|items| !items.is_empty() && items.len() as u64 == recorded) =>
        {
            Settlement::Settled
        }
        (None, None, None) if !any_attempt_started => Settlement::NeverStarted,
        _ => Settlement::Unknown,
    }
}

#[cfg(test)]
mod settlement_tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_a_recorded_nothing_a_full_set_of_restored_receipts_or_no_start_is_settled() {
        let ledger = |receipts: u64, settled: u64, clean: bool| json!({ "receipts": receipts, "settled": settled, "clean": clean, "tokens": 0 });
        // A worker that still holds a token, or could not be asked, proves nothing.
        for tokens in [json!(1), serde_json::Value::Null] {
            let mut held = ledger(0, 0, true);
            held["tokens"] = tokens.clone();
            assert_eq!(
                settlement(Some(&held), None, false, true),
                Settlement::Unknown
            );
            let mut held = ledger(1, 1, true);
            held["tokens"] = tokens;
            assert_eq!(
                settlement(Some(&held), Some(&json!([{}])), true, true),
                Settlement::Unknown
            );
        }
        let one = json!([{}]);
        assert_eq!(
            settlement(Some(&ledger(0, 0, true)), None, false, true),
            Settlement::NoMutation
        );
        assert_eq!(
            settlement(Some(&ledger(1, 1, true)), Some(&one), true, true),
            Settlement::Settled
        );
        assert_eq!(
            settlement(None, None, false, false),
            Settlement::NeverStarted
        );
        for unknown in [
            // Started, and nothing says what happened: no receipt is not proof of no apply.
            settlement(None, None, false, true),
            // Applied with no receipt, outstanding work, a restoration that does not replay, or receipts missing.
            settlement(Some(&ledger(0, 1, true)), None, false, true),
            settlement(Some(&ledger(0, 0, false)), None, false, true),
            settlement(Some(&ledger(1, 1, true)), Some(&one), false, true),
            settlement(Some(&ledger(2, 2, true)), Some(&one), true, true),
            settlement(None, Some(&one), true, true),
        ] {
            assert_eq!(unknown, Settlement::Unknown);
        }
    }
}
