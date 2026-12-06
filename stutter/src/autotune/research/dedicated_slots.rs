//! The dedicated, non-scientific G6 obligation slots as a bounded subphase of the campaign (Audit 30 section 3). A version 2
//! plan reserves them (`ObligationPlanV1`, `DedicatedLongSlot`); this module consumes the reservation: each reserved slot runs
//! once, through a `SlotBackend`, after the scientific studies are decided, and ends in exactly one durable terminal record
//! (executed, blocked or failed) with what it actually spent. Nothing here is scientific (no AB/BA schedule, no retry), grants no
//! authority beyond the reserved slot, and a record is never replaced. A backend that is not available blocks only its own case.
//! The fixture backend of the tests proves this orchestration; it is never a physical pass.
use std::{fs::File, os::fd::AsFd};

use serde::{Deserialize, Serialize};

use super::{ObligationDisposition, ObligationPlanV1, ObligationV1};
use crate::autotune::research::report_store::{read_private, write_new};

const DIR: &str = "dedicated-slots";
const RECORD: &str = "dedicated-slot/v1";

/// What one slot may spend, exactly its reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotBudget {
    pub active_seconds: u64,
    pub settlement_seconds: u64,
    pub evidence_bytes: u64,
}

/// What a backend reports for the one slot it ran.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "constructed by a qualified dedicated-slot backend"
    )
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotRun {
    /// The case ran and left evidence, identified by its digest.
    Executed {
        evidence_sha256: String,
        spent: Spent,
    },
    /// The capability the case needs is not there; nothing was started.
    Blocked { code: &'static str },
    /// It ran and did not hold; the evidence of the failure is kept.
    Failed { code: &'static str, spent: Spent },
    /// A process, transaction or setting may still be owned: no terminal record is written and the campaign keeps its ownership.
    OwnershipUnresolved { code: &'static str },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spent {
    pub active_seconds: u64,
    pub settlement_seconds: u64,
    pub evidence_bytes: u64,
}

pub trait SlotBackend {
    fn run(&mut self, case_id: &str, budget: SlotBudget) -> SlotRun;
}

/// The production backend until a physical one is qualified: every dedicated case is blocked, truthfully, and nothing starts.
pub struct UnavailableBackend;

impl SlotBackend for UnavailableBackend {
    fn run(&mut self, _case_id: &str, _budget: SlotBudget) -> SlotRun {
        SlotRun::Blocked {
            code: "BlockedNoDedicatedSlotBackend",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotRecordV1 {
    pub record: String,
    pub case_id: String,
    pub intent_sha256: String,
    /// `executed`, `blocked` or `failed`.
    pub outcome: String,
    pub code: String,
    pub evidence_sha256: Option<String>,
    pub spent: Spent,
}

/// What `settle_pending` leaves: every reserved slot terminal, or ownership that must be kept.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    Terminal,
    OwnershipUnresolved(&'static str),
}

fn budget_of(slot: &ObligationV1) -> SlotBudget {
    SlotBudget {
        active_seconds: slot.reserved_active_seconds,
        settlement_seconds: slot.reserved_settlement_seconds,
        evidence_bytes: slot.reserved_evidence_bytes,
    }
}

fn dir_of(campaign: &File, uid: u32) -> anyhow::Result<File> {
    let _ = uid;
    match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => Ok(File::from(dir)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            crate::syscall::mkdir_private_at(campaign.as_fd(), DIR)?;
            Ok(File::from(crate::syscall::openat_dir_nofollow(
                campaign.as_fd(),
                DIR,
            )?))
        }
        Err(error) => Err(error.into()),
    }
}

/// The slot's record, if it has one: absent is `None`, an unreadable or foreign one is an error, never absent.
pub fn read_record(
    campaign: &File,
    uid: u32,
    case_id: &str,
) -> anyhow::Result<Option<SlotRecordV1>> {
    let dir = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match read_private(&dir, &format!("{case_id}.json"), uid) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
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

fn fits(spent: &Spent, budget: &SlotBudget) -> bool {
    spent.active_seconds <= budget.active_seconds
        && spent.settlement_seconds <= budget.settlement_seconds
        && spent.evidence_bytes <= budget.evidence_bytes
}

/// Run every reserved dedicated slot that has no terminal record yet, once each, in plan order. A slot that spends beyond its own
/// reservation is recorded as failed with what it really spent (a reservation is a bound, not an allowance), never trimmed.
pub fn settle_pending(
    campaign: &File,
    uid: u32,
    intent: &crate::autotune::research::ResearchIntentV1,
    backend: &mut dyn SlotBackend,
) -> anyhow::Result<Settled> {
    let plan = ObligationPlanV1::for_intent(intent)?;
    let intent_sha256 = intent.digest()?;
    for slot in plan
        .obligations
        .iter()
        .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
    {
        if read_record(campaign, uid, &slot.case_id)?.is_some() {
            continue;
        }
        let budget = budget_of(slot);
        let (outcome, code, evidence_sha256, spent) = match backend.run(&slot.case_id, budget) {
            SlotRun::OwnershipUnresolved { code } => return Ok(Settled::OwnershipUnresolved(code)),
            SlotRun::Blocked { code } => ("blocked", code, None, Spent::default()),
            SlotRun::Failed { code, spent } => ("failed", code, None, spent),
            SlotRun::Executed {
                evidence_sha256,
                spent,
            } if fits(&spent, &budget) => ("executed", "", Some(evidence_sha256), spent),
            SlotRun::Executed { spent, .. } => {
                ("failed", "DedicatedSlotExceededItsReservation", None, spent)
            }
        };
        let record = SlotRecordV1 {
            record: RECORD.into(),
            case_id: slot.case_id.clone(),
            intent_sha256: intent_sha256.clone(),
            outcome: outcome.into(),
            code: code.into(),
            evidence_sha256,
            spent,
        };
        write_new(
            &dir_of(campaign, uid)?,
            &format!("{}.json", slot.case_id),
            &serde_json::to_vec(&record)?,
        )?;
    }
    Ok(Settled::Terminal)
}

/// A terminal record says only what its outcome allows: a blocked slot started nothing (no spend, no evidence), an executed one
/// left exactly its evidence and no failure code, a failed one left a code and no evidence. Anything else is a forged account.
fn outcome_consistent(record: &SlotRecordV1) -> bool {
    let digest = |text: &str| text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit());
    match record.outcome.as_str() {
        "blocked" => {
            record.spent == Spent::default()
                && record.evidence_sha256.is_none()
                && !record.code.is_empty()
        }
        "executed" => {
            record.code.is_empty() && record.evidence_sha256.as_deref().is_some_and(digest)
        }
        "failed" => record.evidence_sha256.is_none() && !record.code.is_empty(),
        _ => false,
    }
}

/// Nothing but the reserved slots' own records may be in the directory: an unknown file is neither ignored nor a record.
fn unexpected_entries(campaign: &File, plan: &ObligationPlanV1) -> anyhow::Result<Option<String>> {
    let dir = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let allowed: std::collections::BTreeSet<String> = plan
        .obligations
        .iter()
        .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
        .map(|slot| format!("{}.json", slot.case_id))
        .collect();
    for (seen, entry) in std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&dir)
    ))?
    .enumerate()
    {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if seen >= 64 || !allowed.contains(&name) {
            return Ok(Some(format!("DedicatedSlotRecordUnexpected:{name}")));
        }
    }
    Ok(None)
}

/// Replay of what the dedicated slots spent against what the plan reserved for them: every record belongs to this intent and a
/// reserved slot, and none spent beyond its own reservation. A reserved slot with no record is not a problem here (it is simply not
/// yet run); reservation is never counted as expenditure.
pub fn replay(
    campaign: &File,
    uid: u32,
    parent: &crate::autotune::research::ResearchIntentV1,
) -> Option<String> {
    let outcome = (|| -> anyhow::Result<Option<String>> {
        let plan = ObligationPlanV1::for_intent(parent)?;
        let intent_sha256 = parent.digest()?;
        for slot in &plan.obligations {
            let Some(record) = read_record(campaign, uid, &slot.case_id)? else {
                continue;
            };
            if slot.disposition != ObligationDisposition::DedicatedLongSlot
                || record.record != RECORD
                || record.case_id != slot.case_id
                || record.intent_sha256 != intent_sha256
            {
                return Ok(Some(format!("DedicatedSlotRecordForeign:{}", slot.case_id)));
            }
            if !fits(&record.spent, &budget_of(slot)) {
                return Ok(Some(format!("DedicatedSlotExceeded:{}", slot.case_id)));
            }
            if !outcome_consistent(&record) {
                return Ok(Some(format!(
                    "DedicatedSlotOutcomeInconsistent:{}",
                    slot.case_id
                )));
            }
        }
        unexpected_entries(campaign, &plan)
    })();
    outcome.unwrap_or_else(|error| Some(format!("DedicatedSlotReplayFailed:{error:#}")))
}

#[cfg(test)]
#[path = "dedicated_slots_tests.rs"]
mod tests;
