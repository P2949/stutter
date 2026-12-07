//! The historical settlement's receipt (Audit 32 section 2): what the settlement was judged on, bound so that a later
//! verification re-derives it from the original records instead of trusting the receipt. Version 3 binds the journal bytes, the
//! adopted try as the journal itself names it on reopening, every other started try with its own records, and the worker
//! history the settlement rested on. A version-2 receipt (adopted files and earlier names only) is kept as written, under its
//! own name, and is never read as proof.
use std::{
    fs::File,
    os::fd::{AsFd, AsRawFd},
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{
    LegacyChain, attempt_population, contradiction, open_study_campaign, open_sub,
    tries::TryEvidence, verify_legacy_chain,
};
use crate::autotune::research::{
    ResearchPhase,
    dispatch_context::read_context,
    driver::build_schedule,
    launch_ticket::{ClaimEvidence, verify_claims_readonly},
    report_store::{read_private, write_new},
    worker_provenance::WorkerHistoryProof,
};

/// The sealed receipt, beside the study's own campaign records. Any earlier version's file is left exactly as it is.
pub const RECEIPT: &str = "historical-settlement-v3.json";

/// What the receipt says was found, each as observed at the first settlement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoricalSettlementV1 {
    pub schema_version: u32,
    /// Always `historical_abort`: the attempt is closed without a result and the campaign is never resumed.
    pub kind: String,
    pub intent_sha256: String,
    pub header_sha256: String,
    pub chain_head_sha256: String,
    pub chain_events: u32,
    pub chain_final_phase: ResearchPhase,
    pub original_boot_id: String,
    pub settled_boot_id: String,
    pub unit_name: String,
    pub invocation_id: Option<String>,
    /// The try the journal itself adopts as unsealed when it is reopened, by directory name.
    pub attempt_dir: String,
    pub tickets_claimed: bool,
    /// Every ticket of the adopted try exactly as read, with the claim marker it carries.
    pub claims: Vec<ClaimEvidence>,
    /// Every file of the adopted try's directory with its digest.
    pub population: Vec<(String, String)>,
    /// Every file of the journal with its digest: the started records, the seals and the kept tries.
    pub journal_population: Vec<(String, String)>,
    /// Every other started try, each sealed in the journal, with its own records and the settlement judged on them.
    pub tries: Vec<TryEvidence>,
    /// The worker history the settlement rested on, as it was read.
    pub worker: WorkerHistoryProof,
    pub decision: String,
    pub settled_unix_seconds: u64,
    /// What the present host's independent witnesses answered at the settlement, typed and kept (Audit 34 section 2): with the
    /// facts the original records give, the decision is re-derived from them, never taken from the receipt's word.
    #[serde(default)]
    pub present: Option<PresentWitnesses>,
}

/// The present host's witness answers a historical settlement was decided on; `None` is a witness that could not answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentWitnesses {
    pub launch_request_settled: Option<bool>,
    pub process_tree_settled: Option<bool>,
    pub outstanding_worker_tokens: Option<usize>,
    pub transactions_restored: Option<bool>,
}

/// Whether the worker evidence a receipt rests on is the kind this intent allows (Audit 34 section 2). An intent that never
/// granted the campaign mutation authority needs no history, and its basis must say so with nothing read; one that granted
/// any needs the worker's raw history, which a receipt's summary alone does not carry, so it is never proof here.
fn worker_basis_sound(
    worker: &WorkerHistoryProof,
    intent: &crate::autotune::research::ResearchIntentV1,
) -> anyhow::Result<()> {
    use crate::autotune::research::worker_provenance::WorkerHistoryBasis;
    anyhow::ensure!(
        intent.actions.is_empty(),
        "HistoricalReceiptNeedsRawWorkerProof: the campaign was granted mutation authority"
    );
    match worker.basis {
        // Nothing to read was needed; anything read is held to the same boot's exact lifecycles, which it has none of.
        WorkerHistoryBasis::IntentExcludesMutation | WorkerHistoryBasis::CompleteHistory => {
            anyhow::ensure!(
                worker.transactions.is_empty(),
                "the settlement receipt names worker transactions for an intent with no mutation authority"
            );
        }
    }
    Ok(())
}

/// The binding every re-run must reproduce; the observation times, boot and worker reading are the first settlement's own.
fn same_binding(a: &HistoricalSettlementV1, b: &HistoricalSettlementV1) -> bool {
    let stable = |r: &HistoricalSettlementV1| {
        (
            (
                r.kind.clone(),
                r.intent_sha256.clone(),
                r.header_sha256.clone(),
                r.chain_head_sha256.clone(),
                r.chain_events,
                r.chain_final_phase,
                r.original_boot_id.clone(),
            ),
            (
                r.unit_name.clone(),
                r.invocation_id.clone(),
                r.attempt_dir.clone(),
            ),
            (r.tickets_claimed, r.claims.clone(), r.population.clone()),
            (
                r.journal_population.clone(),
                r.tries.clone(),
                r.decision.clone(),
            ),
            // The worker reading's position may advance between runs; what it settled may not.
            (r.worker.basis.clone(), r.worker.transactions.clone()),
        )
    };
    stable(a) == stable(b)
}

/// Read a sealed receipt, if one exists. It must be private, ours and this version.
pub fn read_receipt(campaign: &File, uid: u32) -> anyhow::Result<Option<HistoricalSettlementV1>> {
    match read_private(campaign, RECEIPT, uid) {
        Ok(bytes) => {
            let receipt: HistoricalSettlementV1 = serde_json::from_slice(&bytes)
                .map_err(|_| contradiction("an unreadable settlement receipt"))?;
            if receipt.schema_version != 3 || receipt.kind != "historical_abort" {
                return Err(contradiction("an unknown settlement receipt"));
            }
            Ok(Some(receipt))
        }
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Write the receipt once. An existing one must carry the same binding; a different one is a conflict and nothing is replaced.
pub(super) fn seal(
    campaign: &File,
    uid: u32,
    receipt: HistoricalSettlementV1,
) -> anyhow::Result<HistoricalSettlementV1> {
    let bytes = serde_json::to_vec(&receipt)?;
    match write_new(campaign, RECEIPT, &bytes) {
        Ok(()) => Ok(receipt),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            let first = read_receipt(campaign, uid)?
                .ok_or_else(|| anyhow::anyhow!("the settlement receipt vanished"))?;
            if !same_binding(&first, &receipt) {
                return Err(contradiction(
                    "SettlementReceiptConflictsWithTheFirstSettlement",
                ));
            }
            Ok(first)
        }
        Err(error) => Err(error),
    }
}

fn dir_entries(dir: &File) -> anyhow::Result<std::collections::BTreeSet<String>> {
    let mut names = std::collections::BTreeSet::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", dir.as_raw_fd()))? {
        anyhow::ensure!(names.len() < super::MAX_ENTRIES, "too many entries");
        names.insert(
            entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("an entry has an unreadable name"))?,
        );
    }
    Ok(names)
}

/// Re-verify an existing receipt against the original records without any witness: the chain, the journal bytes, the adopted
/// try as the reopened journal names it, every other started try and the exact dispatch population must all be what the
/// settlement was judged on. Retirement relies on this, never on the receipt's own say-so.
pub fn verify_receipt(
    lease_dir: &File,
    study_dir: &Path,
    uid: u32,
) -> anyhow::Result<(LegacyChain, HistoricalSettlementV1)> {
    let chain = verify_legacy_chain(lease_dir, uid)?;
    let campaign = open_study_campaign(study_dir, &chain.intent, uid)?;
    let receipt = read_receipt(&campaign, uid)?
        .ok_or_else(|| anyhow::anyhow!("no historical settlement receipt"))?;
    anyhow::ensure!(
        receipt.intent_sha256 == chain.intent.digest()?
            && receipt.header_sha256 == chain.header_sha256
            && receipt.chain_head_sha256 == chain.chain_head_sha256
            && receipt.chain_events == chain.events
            && receipt.chain_final_phase == chain.final_phase
            && receipt.original_boot_id == chain.intent.boot_id
            && receipt.settled_boot_id != receipt.original_boot_id,
        "the settlement receipt is not for this campaign chain"
    );
    let changed = "the evidence the settlement was judged on has changed";
    let (journal_dir, dispatch, evidence) = (
        open_sub(&campaign, "journal", uid)?,
        open_sub(&campaign, "dispatch", uid)?,
        open_sub(&campaign, "evidence", uid)?,
    );
    anyhow::ensure!(dir_entries(&evidence)?.is_empty(), "{changed}");
    anyhow::ensure!(
        attempt_population(&journal_dir, uid)? == receipt.journal_population,
        "{changed}"
    );
    // The adopted try is the journal's own answer on reopening, never the receipt's.
    let (journal, adopted) = crate::autotune::research::ResearchJournal::open_for_recovery(
        journal_dir.into(),
        uid,
        build_schedule(&chain.intent)?,
    )?;
    let sealed: Vec<String> = journal
        .sealed_tries_of_recovery()?
        .iter()
        .map(|slot| slot.dir_name())
        .collect();
    let recorded: Vec<String> = receipt.tries.iter().map(|t| t.dir.clone()).collect();
    let mut expected: std::collections::BTreeSet<String> = recorded.iter().cloned().collect();
    expected.insert(receipt.attempt_dir.clone());
    anyhow::ensure!(
        adopted.map(|slot| slot.dir_name()).as_ref() == Some(&receipt.attempt_dir)
            && {
                let mut sealed = sealed;
                sealed.sort_unstable();
                sealed == recorded
            }
            && dir_entries(&dispatch)? == expected,
        "{changed}"
    );
    let check = |name: &str,
                 claims: &[ClaimEvidence],
                 population: &[(String, String)]|
     -> anyhow::Result<bool> {
        let attempt = File::from(crate::syscall::openat_dir_nofollow(dispatch.as_fd(), name)?);
        let context = read_context(&attempt, uid)?;
        Ok(context.intent.digest()? == receipt.intent_sha256
            && verify_claims_readonly(&attempt, uid, &context)? == claims
            && attempt_population(&attempt, uid)? == population)
    };
    anyhow::ensure!(
        check(&receipt.attempt_dir, &receipt.claims, &receipt.population)?,
        "{changed}"
    );
    for earlier in &receipt.tries {
        anyhow::ensure!(
            check(&earlier.dir, &earlier.claims, &earlier.population)?,
            "{changed}"
        );
    }
    verify_semantics(&dispatch, uid, &chain, &receipt)?;
    Ok((chain, receipt))
}

/// The receipt's own claims re-derived (Audit 34 section 2), beyond its file populations: the unit and invocation its adopted
/// try's launch record names, whether a ticket was claimed and a launch requested, the decision those facts and the kept
/// present-host witness answers give, the settling boot, and a worker basis this intent allows.
fn verify_semantics(
    dispatch: &File,
    uid: u32,
    chain: &LegacyChain,
    receipt: &HistoricalSettlementV1,
) -> anyhow::Result<()> {
    use crate::autotune::research::{
        dispatch_context::launch_marker_present,
        launch_record::read_launch_record_of_boot,
        recovery_plan::{
            AttemptState, Observations, RecoveryDecision, decide_historical, facts_from,
        },
        user_launcher::launch_unit_name,
    };
    let contradicted = "the settlement receipt contradicts its own records";
    let attempt = File::from(crate::syscall::openat_dir_nofollow(
        dispatch.as_fd(),
        &receipt.attempt_dir,
    )?);
    let context = read_context(&attempt, uid)?;
    let unit = launch_unit_name(
        &receipt.intent_sha256,
        context.slot.index,
        context.slot.attempt,
    )?;
    let record = read_launch_record_of_boot(&attempt, uid, &chain.intent.boot_id)?;
    let ticket_claimed = receipt
        .claims
        .iter()
        .any(|claim| claim.claim_marker.as_deref() == Some(claim.ticket_sha256.as_str()));
    let launch_requested = record.sent || launch_marker_present(&attempt, uid)? || ticket_claimed;
    anyhow::ensure!(
        receipt.unit_name == unit
            && record.unit_name.as_deref().is_none_or(|name| name == unit)
            && receipt.invocation_id == record.invocation_id
            && receipt.tickets_claimed == ticket_claimed
            && stutter_core::boot::valid_boot_id(&receipt.settled_boot_id),
        "{contradicted}"
    );
    let present = receipt.present.as_ref().ok_or_else(|| {
        anyhow::anyhow!("the settlement receipt keeps no present-host witness answers")
    })?;
    let decided = decide_historical(&facts_from(&Observations {
        attempt: AttemptState::StartedUnsealed,
        same_boot: false,
        launch_requested,
        ticket_claimed,
        launch_request_settled: present.launch_request_settled,
        process_tree_settled: present.process_tree_settled,
        outstanding_worker_tokens: present.outstanding_worker_tokens,
        transactions_restored: present.transactions_restored,
    }));
    anyhow::ensure!(
        matches!(decided, RecoveryDecision::RetireAndSealFailed(code) if code == receipt.decision),
        "{contradicted}"
    );
    worker_basis_sound(&receipt.worker, &chain.intent)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autotune::research::worker_provenance::WorkerHistoryBasis;

    fn proof(basis: WorkerHistoryBasis, transactions: &[&str]) -> WorkerHistoryProof {
        WorkerHistoryProof {
            basis,
            first_seq: None,
            last_seq: None,
            head_hash: None,
            transactions: transactions.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    /// Audit 34 section 2: an observation-only intent's absence of mutation authority is proven from the intent itself; a
    /// receipt naming worker transactions for it, or any receipt for an intent granted mutation authority, is not proof.
    #[test]
    fn only_an_intent_without_mutation_authority_settles_on_a_receipt_worker_summary() {
        let mut intent = crate::autotune::research::tests::intent();
        intent.actions.clear();
        assert!(
            worker_basis_sound(
                &proof(WorkerHistoryBasis::IntentExcludesMutation, &[]),
                &intent
            )
            .is_ok()
        );
        assert!(
            worker_basis_sound(&proof(WorkerHistoryBasis::CompleteHistory, &[]), &intent).is_ok()
        );
        assert!(
            worker_basis_sound(
                &proof(WorkerHistoryBasis::IntentExcludesMutation, &["t"]),
                &intent
            )
            .is_err()
        );
        intent.actions = vec![crate::autotune::research::ResearchAction::CpuAffinityProfile];
        let error = worker_basis_sound(&proof(WorkerHistoryBasis::CompleteHistory, &[]), &intent)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("HistoricalReceiptNeedsRawWorkerProof"),
            "{error}"
        );
    }
}
