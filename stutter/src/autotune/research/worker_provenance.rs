//! The privileged worker is the only process that applies and restores the action. It exports its own account of every
//! transaction it issued (`daemon::privilege::research_export`): an append-only, hash-chained record of each
//! transaction's lifecycle naming the exact transaction (the digest of the token the worker issued), the operation and
//! the target process the plan was frozen on. The gate's receipts and the controller's journal are the controller
//! side's account; this is the worker's. The campaign archives the contiguous run of the export that covers the
//! study's attempts, and the replay checks, before it joins anything:
//!
//! - the archived run is internally intact: every record's hash matches its body, each chains to the one before it, the
//!   sequence has no gap, and no record says an earlier write was dropped or the chain restarted;
//!
//! and then for every receipt:
//!
//! - exactly one transaction of the authorized action was issued for the receipt's own process (pid and start
//!   ticks), and its lifecycle is, in order, prepared, applied and restored, each successful, inside the receipt's
//!   window; a transaction of the same action on another process never stands in for it;
//! - every record of that transaction is of the campaign's own boot, stamped inside the receipt's window, in time order;
//! - no other transaction, of this or any other action family, was applied during the study's attempts, so nothing the
//!   worker did is unaccounted for.
//!
//! The archive is copied from the worker's export by the resident runtime during a physical run; nothing here
//! fabricates one.

use serde_json::Value;

use super::{ResearchAction, child_verify::AttemptProcess};
use crate::daemon::privilege::research_export::{GENESIS, record_hash};

/// The file, beside the study, holding the archived run of the worker's transaction export.
pub const FILE: &str = "worker-transactions.json";
/// The worker's clock and the gate's are both whole-second wall clocks read at different moments.
const SLACK_SECONDS: u64 = 2;

fn prefix(action: ResearchAction) -> &'static str {
    match action {
        ResearchAction::CpuAffinityProfile => "cpu-affinity-profile:",
        ResearchAction::CgroupPlacement => "cgroup:",
    }
}

fn seconds(record: &Value) -> u64 {
    record["unix_nanos"]
        .as_str()
        .and_then(|nanos| nanos.parse::<u128>().ok())
        .map_or(u64::MAX, |nanos| {
            u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX)
        })
}

/// Why the archived run is not an intact, gapless stretch of the worker's chain, or `Ok`.
pub fn intact(records: &[Value]) -> Result<(), &'static str> {
    let mut expected: Option<(u64, String)> = None;
    for record in records {
        let mut body = record.clone();
        let Some(hash) = body
            .as_object_mut()
            .and_then(|object| object.remove("hash"))
            .and_then(|hash| hash.as_str().map(str::to_owned))
        else {
            return Err("WorkerTransactionsUnreadable");
        };
        let (Some(seq), Some(prev)) = (body["seq"].as_u64(), body["prev"].as_str()) else {
            return Err("WorkerTransactionsUnreadable");
        };
        if record_hash(&body) != hash {
            return Err("WorkerTransactionChainBroken");
        }
        if let Some((last_seq, last_hash)) = &expected
            && (seq != last_seq + 1 || prev != last_hash)
        {
            return Err("WorkerTransactionChainBroken");
        }
        if body["dropped_before"].as_u64().unwrap_or(0) != 0 {
            return Err("WorkerTransactionExportLossy");
        }
        if ![
            "prepared",
            "applied",
            "restored",
            "restore_failed",
            "voided",
            "request_refused",
        ]
        .contains(&body["event"].as_str().unwrap_or(""))
        {
            return Err("WorkerTransactionEventUnknown");
        }
        if body.get("chain_restarted").is_some() || (prev == GENESIS && seq != 1) {
            return Err("WorkerTransactionExportLossy");
        }
        expected = Some((seq, hash));
    }
    Ok(())
}

/// Exactly prepared, applied, restored, in that order, each successful, all of the campaign's boot and of one action,
/// operation and process, each stamped inside `[from, to]` and none before the one it follows: a repeated, missing, extra
/// or out-of-window record is not the lifecycle of the receipt's transaction.
fn lifecycle_is_exact(
    records: &[Value],
    transaction: &str,
    boot_id: &str,
    (from, to): (u64, u64),
) -> Result<(), &'static str> {
    let own: Vec<&Value> = records
        .iter()
        .filter(|record| record["transaction"].as_str() == Some(transaction))
        .collect();
    let events: Vec<&str> = own
        .iter()
        .map(|record| record["event"].as_str().unwrap_or(""))
        .collect();
    if events.contains(&"restore_failed")
        || own.iter().any(|record| record["success"] != true)
        || events == ["prepared", "applied"]
    {
        return Err("WorkerTransactionNotRestored");
    }
    let same = ["boot_id", "action_id", "operation", "process"]
        .iter()
        .all(|field| own.iter().all(|record| record[*field] == own[0][*field]));
    if events != ["prepared", "applied", "restored"] || !same {
        return Err("WorkerTransactionsDoNotMatchReceipts");
    }
    if own[0]["boot_id"].as_str() != Some(boot_id) {
        return Err("WorkerTransactionFromAnotherBoot");
    }
    let stamps: Vec<u64> = own.iter().map(|record| seconds(record)).collect();
    if stamps.iter().any(|at| !(from..=to).contains(at)) || !stamps.is_sorted() {
        return Err("WorkerTransactionOutsideTheReceiptWindow");
    }
    Ok(())
}

/// Whether the worker's own account shows every transaction it issued for the process (`pid`, `start_ticks`) of an attempt that
/// never completed prepared, applied and restored, each successfully, with the export intact. A process the worker has no
/// transaction for is not shown restored: the gate's account alone does not say so.
pub fn unsealed_restored(
    records: &[Value],
    pid: u64,
    start_ticks: u64,
) -> Result<(), &'static str> {
    intact(records)?;
    let mut transactions: Vec<&str> = records
        .iter()
        .filter(|record| {
            record["event"] != "request_refused"
                && record["process"]["pid"].as_u64() == Some(pid)
                && record["process"]["start_ticks"].as_u64() == Some(start_ticks)
        })
        .filter_map(|record| record["transaction"].as_str())
        .collect();
    transactions.sort_unstable();
    transactions.dedup();
    if transactions.is_empty() {
        return Err("WorkerTransactionsDoNotMatchReceipts");
    }
    for transaction in transactions {
        let boot = records
            .iter()
            .find(|record| record["transaction"].as_str() == Some(transaction))
            .and_then(|record| record["boot_id"].as_str())
            .unwrap_or("");
        lifecycle_is_exact(records, transaction, boot, (0, u64::MAX))?;
    }
    Ok(())
}

/// The worker-history failures no later look can change: the history the worker wrote is broken, lossy, or shows a transaction
/// that did not settle. An unavailable, rotating or uncovering export may still change and is not among them.
pub fn is_irrecoverable(code: &str) -> bool {
    [
        "WorkerTransactionChainBroken",
        "WorkerTransactionExportLossy",
        "WorkerTransactionEventUnknown",
        "WorkerTransactionNotRestored",
        "WorkerTransactionsDoNotMatchReceipts",
        "WorkerTransactionFromAnotherBoot",
    ]
    .contains(&code)
}

/// What a historical settlement's worker obligation rests on (Audit 32 section 2): an exported history that covers the campaign,
/// or a frozen intent that never granted the campaign any mutation authority. A missing, rotated-away or partial history proves
/// neither and is never read as "nothing happened".
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerHistoryBasis {
    CompleteHistory,
    IntentExcludesMutation,
}

/// The worker evidence a historical settlement actually used, kept in its receipt rather than reduced to a yes.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkerHistoryProof {
    pub basis: WorkerHistoryBasis,
    /// The first and last record of the export read, and the head it ended at; `None` when there was no export to read.
    pub first_seq: Option<u64>,
    pub last_seq: Option<u64>,
    pub head_hash: Option<String>,
    /// Every transaction of the original boot, each with an exact settled lifecycle.
    pub transactions: Vec<String>,
}

/// Whether the worker's history settles everything the original boot (`boot_id`) could have had it do for a campaign issued at
/// `issued`. With an export, it must be intact, cover the campaign (its first retained record predates the campaign), and every transaction of that boot must be exactly prepared→applied→restored or
/// prepared→voided, each successful. Without one, only an observation-only intent (no actions) settles the obligation.
pub fn historical_history(
    records: &[Value],
    boot_id: &str,
    issued: u64,
    observation_only: bool,
) -> Result<WorkerHistoryProof, &'static str> {
    if records.is_empty() {
        return if observation_only {
            Ok(WorkerHistoryProof {
                basis: WorkerHistoryBasis::IntentExcludesMutation,
                first_seq: None,
                last_seq: None,
                head_hash: None,
                transactions: Vec::new(),
            })
        } else {
            Err("WorkerHistoryUnavailable")
        };
    }
    intact(records)?;
    let first = &records[0];
    // A chain that starts at genesis proves nothing by itself: the export lives in the worker's runtime directory, so a
    // reboot erases it and the next record starts a new chain. Only records older than the campaign cover it.
    let anchored = seconds(first) < issued;
    if !anchored && !observation_only {
        return Err("WorkerHistoryDoesNotCoverTheCampaign");
    }
    let mut transactions: Vec<&str> = records
        .iter()
        .filter(|record| {
            record["boot_id"].as_str() == Some(boot_id) && record["event"] != "request_refused"
        })
        .filter_map(|record| record["transaction"].as_str())
        .collect();
    transactions.sort_unstable();
    transactions.dedup();
    for transaction in &transactions {
        let own: Vec<&Value> = records
            .iter()
            .filter(|record| record["transaction"].as_str() == Some(*transaction))
            .collect();
        let events: Vec<&str> = own
            .iter()
            .map(|record| record["event"].as_str().unwrap_or(""))
            .collect();
        if events == ["prepared", "voided"] {
            if own.iter().any(|record| record["success"] != true)
                || own
                    .iter()
                    .any(|record| record["boot_id"] != own[0]["boot_id"])
            {
                return Err("WorkerTransactionNotRestored");
            }
            continue;
        }
        lifecycle_is_exact(records, transaction, boot_id, (0, u64::MAX))?;
    }
    let last = records.last().unwrap_or(first);
    Ok(WorkerHistoryProof {
        basis: if anchored {
            WorkerHistoryBasis::CompleteHistory
        } else {
            WorkerHistoryBasis::IntentExcludesMutation
        },
        first_seq: first["seq"].as_u64(),
        last_seq: last["seq"].as_u64(),
        head_hash: last["hash"].as_str().map(str::to_owned),
        transactions: transactions.into_iter().map(str::to_owned).collect(),
    })
}

/// Why the archived worker transactions do not corroborate these receipts, or `Ok`.
pub fn verify(
    bytes: &[u8],
    action: ResearchAction,
    boot_id: &str,
    receipts: &Value,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    let records: Vec<Value> =
        serde_json::from_slice(bytes).map_err(|_| "WorkerTransactionsUnreadable")?;
    let receipts = receipts.as_array().ok_or("WorkerTransactionsUnreadable")?;
    intact(&records)?;
    let mine: Vec<&Value> = records
        .iter()
        .filter(|record| {
            record["action_id"]
                .as_str()
                .is_some_and(|id| id.starts_with(prefix(action)))
        })
        .collect();
    let mut claimed: Vec<&str> = Vec::new();
    for receipt in receipts {
        let (Some(permitted), Some(settled), Some(pid), Some(start_ticks)) = (
            receipt["permitted_unix"].as_u64(),
            receipt["settled_unix"].as_u64(),
            receipt["pid"].as_u64(),
            receipt["start_ticks"].as_u64(),
        ) else {
            return Err("WorkerTransactionsDoNotMatchReceipts");
        };
        let (from, to) = (
            permitted.saturating_sub(SLACK_SECONDS),
            settled.saturating_add(SLACK_SECONDS),
        );
        // The transactions of this action issued for exactly this process.
        let mut transactions: Vec<&str> = mine
            .iter()
            .filter(|record| {
                record["process"]["pid"].as_u64() == Some(pid)
                    && record["process"]["start_ticks"].as_u64() == Some(start_ticks)
            })
            .filter_map(|record| record["transaction"].as_str())
            .collect();
        transactions.sort_unstable();
        transactions.dedup();
        let Some(&transaction) = transactions.iter().find(|transaction| {
            mine.iter().any(|record| {
                record["transaction"].as_str() == Some(**transaction)
                    && record["event"] == "applied"
                    && (from..=to).contains(&seconds(record))
            })
        }) else {
            return Err("WorkerTransactionsDoNotMatchReceipts");
        };
        if claimed.contains(&transaction) {
            return Err("WorkerTransactionsDoNotMatchReceipts");
        }
        claimed.push(transaction);
        // Its whole lifecycle, searched over every record so that none under another action id is overlooked.
        lifecycle_is_exact(&records, transaction, boot_id, (from, to))?;
    }
    // Anything applied during the study's attempts that no receipt claims is a foreign action, whatever its family: the
    // study permits one action, and research suppresses every other autonomous mutation.
    let during_attempts = |record: &&Value| {
        processes.iter().any(|process| {
            (process.started_unix..=process.completed_unix).contains(&seconds(record))
        })
    };
    let foreign = records
        .iter()
        .filter(|record| record["event"] == "applied")
        .filter(during_attempts)
        .filter(|record| {
            record["transaction"]
                .as_str()
                .is_none_or(|transaction| !claimed.contains(&transaction))
        })
        .count();
    if foreign != 0 {
        return Err("WorkerTransactionsHaveAnUnaccountedApply");
    }
    Ok(())
}

/// Whether the controller's transaction for every receipt is the very transaction the worker issued: the digest of the
/// rollback token the controller's journal kept is the transaction the worker's export applied on the receipt's own
/// process, inside the receipt's window, and no two receipts share one. Process identity alone could pair a receipt with
/// a different transaction on the same process; the token digest is what the worker itself named.
pub fn bind_controller_tokens(
    journal: &[u8],
    receipts: &Value,
    worker: &[u8],
) -> Result<(), &'static str> {
    use crate::autotune::controller_journal::ControllerJournalRecord;
    const REFUSED: &str = "ControllerTransactionIsNotTheWorkers";
    let journal: Vec<ControllerJournalRecord> =
        serde_json::from_slice(journal).map_err(|_| "ControllerJournalUnreadable")?;
    let worker: Vec<Value> =
        serde_json::from_slice(worker).map_err(|_| "WorkerTransactionsUnreadable")?;
    let receipts = receipts.as_array().ok_or(REFUSED)?;
    let mut digests: Vec<String> = Vec::new();
    for receipt in receipts {
        let (Some(name), Some(permitted), Some(settled), Some(pid), Some(start_ticks)) = (
            receipt["transaction"].as_str(),
            receipt["permitted_unix"].as_u64(),
            receipt["settled_unix"].as_u64(),
            receipt["pid"].as_u64(),
            receipt["start_ticks"].as_u64(),
        ) else {
            return Err(REFUSED);
        };
        // The token appears in the states from the apply on; the history check holds them all to one token.
        let token = journal
            .iter()
            .filter(|record| {
                record
                    .experiment_id
                    .as_ref()
                    .is_some_and(|id| id.as_str() == name)
            })
            .find_map(|record| record.rollback_token.as_ref())
            .ok_or(REFUSED)?;
        let digest = crate::daemon::privilege::rollback_snapshot_digest(token);
        let (from, to) = (
            permitted.saturating_sub(SLACK_SECONDS),
            settled.saturating_add(SLACK_SECONDS),
        );
        let applied = worker.iter().any(|record| {
            record["transaction"].as_str() == Some(digest.as_str())
                && record["event"] == "applied"
                && record["success"] == true
                && record["process"]["pid"].as_u64() == Some(pid)
                && record["process"]["start_ticks"].as_u64() == Some(start_ticks)
                && (from..=to).contains(&seconds(record))
        });
        if !applied || digests.contains(&digest) {
            return Err(REFUSED);
        }
        digests.push(digest);
    }
    Ok(())
}

#[cfg(test)]
#[path = "worker_provenance_tests.rs"]
mod tests;
