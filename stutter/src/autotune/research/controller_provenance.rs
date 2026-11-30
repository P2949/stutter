//! The action gate's receipts are the gate's own account of what it permitted and saw. Whether the controller really
//! selected, applied, verified and reverted that action is the controller's own journal's to say, so the campaign
//! keeps an archive of the controller's journal records (`ControllerJournalRecord`, the production type, every state
//! each transaction was written in, in order) and the replay joins every receipt to its transaction: the same
//! transaction throughout (action, process, token), no fault at any state, ending in a verified rollback of the recorded
//! token, all inside the attempt the receipt is attributed to. A receipt the controller's journal does not corroborate, and a journal record for the
//! game that no receipt accounts for, both refuse the study. The archive is copied from the controller's journal by
//! the resident runtime during a physical run; nothing here fabricates one.

use serde_json::Value;

use super::{ResearchAction, child_verify::AttemptProcess};
use crate::autotune::controller_journal::{ControllerJournalRecord, ControllerJournalState};

/// The file, beside the study, holding the archived controller journal records.
pub const FILE: &str = "controller-journal.json";
/// The largest archived controller journal or worker run read back: every state of every transaction of a study.
pub(crate) const MAX_BYTES: u64 = 1024 * 1024;

/// The production action-id prefix of an authorized action.
fn action_prefix(action: ResearchAction) -> &'static str {
    match action {
        ResearchAction::CpuAffinityProfile => "cpu-affinity-profile:",
        ResearchAction::CgroupPlacement => "cgroup:",
    }
}

fn names_process(identity: &str, pid: u64, start_ticks: u64) -> bool {
    let prefix = format!("pid:{pid}:starttime:{start_ticks}");
    identity == prefix || identity.starts_with(&format!("{prefix}:"))
}

/// Where a state stands in a transaction's one direction of travel; `None` for a state no transaction passes through.
fn rank(state: ControllerJournalState) -> Option<u8> {
    use ControllerJournalState as S;
    match state {
        S::Planned => Some(0),
        S::Preflighted => Some(1),
        S::Applying => Some(2),
        S::Applied => Some(3),
        S::Verifying => Some(4),
        S::Measuring => Some(5),
        S::Keeping => Some(6),
        S::Reverting => Some(7),
        S::Reverted => Some(8),
        S::Clean | S::Faulted => None,
    }
}

/// A tested transaction was written `applying` first (before anything was changed) and `measuring` before its end: a
/// history without them is not the record of an experiment. Every earlier state is of the same action, process and token
/// as the last, none faulted, none followed a verified end, and their stamps never go back.
fn consistent(
    own: &[&ControllerJournalRecord],
    last: &ControllerJournalRecord,
) -> Result<(), &'static str> {
    let complete = own
        .first()
        .is_some_and(|record| record.state == ControllerJournalState::Applying)
        && own
            .iter()
            .any(|record| record.state == ControllerJournalState::Measuring);
    let mut updated = 0u128;
    let mut reached = 0u8;
    for (index, record) in own.iter().enumerate() {
        if record.fault_reason.is_some() || record.state == ControllerJournalState::Faulted {
            return Err("ControllerJournalNotRestored");
        }
        if record.state == ControllerJournalState::Reverted && index + 1 != own.len() {
            return Err("ControllerJournalHistoryInconsistent");
        }
        let same = record
            .action_id
            .as_ref()
            .is_none_or(|id| Some(id) == last.action_id.as_ref())
            && record
                .target_identity
                .as_ref()
                .is_none_or(|target| Some(target) == last.target_identity.as_ref())
            && record
                .rollback_token
                .as_ref()
                .is_none_or(|token| Some(token) == last.rollback_token.as_ref());
        // A transaction never goes back: no measuring after it began reverting, no keeping before it was applying.
        let Some(position) = rank(record.state).filter(|position| *position >= reached) else {
            return Err("ControllerJournalHistoryInconsistent");
        };
        reached = position;
        let stamp = record.updated_unix_nanos.unwrap_or(updated);
        if !same || stamp < updated {
            return Err("ControllerJournalHistoryInconsistent");
        }
        updated = stamp;
    }
    if !complete {
        return Err("ControllerJournalHistoryIncomplete");
    }
    Ok(())
}

/// Why the archived journal does not corroborate these receipts, or `Ok`.
pub fn verify(
    bytes: &[u8],
    action: ResearchAction,
    receipts: &Value,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    let records: Vec<ControllerJournalRecord> =
        serde_json::from_slice(bytes).map_err(|_| "ControllerJournalUnreadable")?;
    let receipts = receipts.as_array().ok_or("ControllerJournalUnreadable")?;
    let transactions: std::collections::BTreeSet<Option<&str>> = records
        .iter()
        .map(|record| record.experiment_id.as_ref().map(|id| id.as_str()))
        .collect();
    if transactions.len() != receipts.len() {
        return Err("ControllerJournalDoesNotMatchReceipts");
    }
    let mut seen = std::collections::BTreeSet::new();
    for receipt in receipts {
        let transaction = receipt["transaction"]
            .as_str()
            .ok_or("ControllerJournalDoesNotMatchReceipts")?;
        let (Some(pid), Some(start_ticks)) =
            (receipt["pid"].as_u64(), receipt["start_ticks"].as_u64())
        else {
            return Err("ControllerJournalDoesNotMatchReceipts");
        };
        let own: Vec<&ControllerJournalRecord> = records
            .iter()
            .filter(|record| {
                record
                    .experiment_id
                    .as_ref()
                    .is_some_and(|id| id.as_str() == transaction)
            })
            .collect();
        // The last state written is how the transaction ended.
        let Some(&record) = own.last() else {
            return Err("ControllerJournalDoesNotMatchReceipts");
        };
        consistent(&own, record)?;
        if !seen.insert(transaction.to_owned()) {
            return Err("ControllerJournalDoesNotMatchReceipts");
        }
        if !record
            .action_id
            .as_ref()
            .is_some_and(|id| id.as_str().starts_with(action_prefix(action)))
        {
            return Err("ControllerJournalForAnotherAction");
        }
        if !record
            .target_identity
            .as_deref()
            .is_some_and(|identity| names_process(identity, pid, start_ticks))
        {
            return Err("ControllerJournalForAnotherProcess");
        }
        if record.state != ControllerJournalState::Reverted
            || record.verify_result.as_deref() != Some("rollback_verified")
            || record.rollback_token.is_none()
            || record.fault_reason.is_some()
        {
            return Err("ControllerJournalNotRestored");
        }
        let begun = own
            .iter()
            .filter_map(|record| record.phase_started_unix_nanos)
            .min();
        let (Some(begun), Some(ended)) = (begun, record.updated_unix_nanos) else {
            return Err("ControllerJournalNotRestored");
        };
        let process = processes
            .iter()
            .find(|p| u64::from(p.pid.as_u32()) == pid && p.start_ticks == start_ticks)
            .ok_or("ControllerJournalForAnotherProcess")?;
        let seconds = |nanos: u128| u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
        if begun > ended
            || seconds(begun) < process.started_unix
            || seconds(ended) > process.completed_unix
        {
            return Err("ControllerJournalOutsideTheAttempt");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "controller_provenance_tests.rs"]
mod tests;
