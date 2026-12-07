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

pub(crate) const DIR: &str = "dedicated-slots";
const RECORD: &str = "dedicated-slot/v1";

/// What one slot may spend, exactly its reservation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotBudget {
    pub active_seconds: u64,
    pub settlement_seconds: u64,
    pub evidence_bytes: u64,
}

/// What a backend reports for the one slot it ran.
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

/// One bounded tick of a running slot (Audit 32 section 4): the controller's tick is never held while a case runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SlotPoll {
    Pending,
    Finished(SlotRun),
}

pub trait SlotBackend {
    /// Whether the case can run at all on this host: `Some(code)` blocks it before anything is started or recorded as started.
    fn blocked(&mut self, case_id: &str) -> Option<&'static str>;
    /// Advance the case by one bounded tick. Called only once the slot's started record is durable, and only in the process
    /// that wrote it. `fence` is the controller's own launch fence for this tick (the lease's durable launching transition):
    /// nothing may be armed or launched without it. `Err` is a refusal or failure the controller handles as it does a
    /// scientific tick's, never a terminal outcome of the slot.
    fn poll(
        &mut self,
        case_id: &str,
        budget: SlotBudget,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll>;
    /// The case's terminal record is durable. Until this is called, polling a finished case again returns the same outcome,
    /// so a failed record write neither loses a finished slot's outcome nor runs it again.
    fn recorded(&mut self, _case_id: &str) {}
    /// A slot an earlier process started and did not finish: settle it from its own records, never run it again. Without a
    /// backend that can prove the settlement, the ownership stays unresolved.
    fn settle_interrupted(&mut self, _case_id: &str) -> SlotRun {
        SlotRun::OwnershipUnresolved {
            code: "DedicatedSlotInterrupted",
        }
    }
}

/// A backend with no host: every dedicated case is blocked, truthfully, and nothing starts (tests of the orchestration).
#[cfg(test)]
pub struct UnavailableBackend;

#[cfg(test)]
impl SlotBackend for UnavailableBackend {
    fn blocked(&mut self, _case_id: &str) -> Option<&'static str> {
        Some("BlockedNoDedicatedSlotBackend")
    }

    fn poll(
        &mut self,
        _case_id: &str,
        _budget: SlotBudget,
        _fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<SlotPoll> {
        Ok(SlotPoll::Finished(SlotRun::Blocked {
            code: "BlockedNoDedicatedSlotBackend",
        }))
    }
}

const STARTED: &str = "dedicated-slot-started/v1";

/// Written, durably and never replaced, before a slot's backend is first polled: what was started, for which intent, plan and
/// boot. A restart that finds it without a terminal record knows the slot may own something and never starts it again.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotStartedV1 {
    pub record: String,
    pub case_id: String,
    pub intent_sha256: String,
    pub plan_sha256: String,
    pub boot_id: String,
    pub started_unix: u64,
}

fn started_name(case_id: &str) -> String {
    format!("{case_id}.started.json")
}

/// The slot's started record, if it has one; an unreadable one is an error, never absent.
pub fn read_started(
    campaign: &File,
    uid: u32,
    case_id: &str,
) -> anyhow::Result<Option<SlotStartedV1>> {
    let dir = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        Ok(dir) => File::from(dir),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    match read_private(&dir, &started_name(case_id), uid) {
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

fn plan_sha256(plan: &ObligationPlanV1) -> anyhow::Result<String> {
    Ok(stutter_core::hash::sha256_hex(&serde_json::to_vec(plan)?))
}

fn started_is_own(started: &SlotStartedV1, case_id: &str, intent_sha256: &str, plan: &str) -> bool {
    started.record == STARTED
        && started.case_id == case_id
        && started.intent_sha256 == intent_sha256
        && started.plan_sha256 == plan
        && stutter_core::boot::valid_boot_id(&started.boot_id)
}

/// What the campaign's own records say of one reserved dedicated slot (Audit 34 section 3D), reconciled both ways between the
/// frozen plan, the durable started record, the terminal record and the launch tree, so a restart never mistakes a slot that
/// started for one that did not.
pub(crate) enum SlotState {
    /// No started record, terminal record or launch tree: nothing was started.
    NotStarted,
    /// It has its terminal record; its complete launch tree, if any, is what replay and retirement re-prove.
    Recorded {
        launch: Option<(File, crate::autotune::research::ResearchIntentV1)>,
    },
    /// Started and interrupted before its launch tree held anything that could launch (no tree, or a partial one of empty
    /// directories): provably nothing launched. The bytes are what the partial tree holds.
    Prelaunch { tree_bytes: u64 },
    /// Started and interrupted with its complete launch tree: settled through its own journal and driver.
    Interrupted {
        launch: File,
        intent: crate::autotune::research::ResearchIntentV1,
    },
}

/// The launch tree of `case`: complete (its stored intent the derived one), partial (empty directories only, no intent yet) or
/// absent. Anything else, or a foreign intent, is an error.
enum Tree {
    Absent,
    Partial(u64),
    Complete(Box<(File, crate::autotune::research::ResearchIntentV1)>),
}

fn tree_of(
    campaign: &File,
    uid: u32,
    parent: &crate::autotune::research::ResearchIntentV1,
    slot: &ObligationV1,
) -> anyhow::Result<Tree> {
    use std::os::unix::fs::MetadataExt;
    let Some(launch) = proof::open_launch(campaign, &slot.case_id)? else {
        return Ok(Tree::Absent);
    };
    let meta = launch.metadata()?;
    anyhow::ensure!(
        meta.uid() == uid && meta.mode() & 0o077 == 0,
        "untrusted dedicated slot directory"
    );
    let names = proof::names_of(&launch)?;
    if names.iter().any(|name| name == "intent.json") {
        let intent = proof::slot_intent(parent, &slot.case_id, budget_of(slot))?;
        anyhow::ensure!(
            read_private(&launch, "intent.json", uid)? == serde_json::to_vec(&intent)?,
            "UnsafeToResume: a dedicated slot intent is not derived from the campaign's"
        );
        return Ok(Tree::Complete(Box::new((launch, intent))));
    }
    // The launch tree is created, then its three directories, then its intent: before the intent nothing could be armed.
    for name in &names {
        anyhow::ensure!(
            ["journal", "dispatch", "evidence"].contains(&name.as_str()),
            "UnsafeToResume: a partial dedicated slot tree holds {name}"
        );
        let sub = File::from(crate::syscall::openat_dir_nofollow(launch.as_fd(), name)?);
        anyhow::ensure!(
            proof::names_of(&sub)?.is_empty(),
            "UnsafeToResume: a partial dedicated slot tree is not empty"
        );
    }
    Ok(Tree::Partial(
        crate::autotune::research::campaign_budget::tree_bytes(&launch)?,
    ))
}

/// Every reserved dedicated slot of the campaign's frozen plan, in plan order, with what its records say. A launch tree for no
/// reserved slot, a tree or terminal outcome without the started record it needs, a blocked slot with a tree, or a started
/// record that is not this campaign's is an error: ambiguity keeps the campaign fenced and is never rerun.
pub(crate) fn population(
    campaign: &File,
    uid: u32,
    parent: &crate::autotune::research::ResearchIntentV1,
) -> anyhow::Result<Vec<(String, SlotState)>> {
    let plan = ObligationPlanV1::for_intent(parent)?;
    let (intent_sha256, plan_digest) = (parent.digest()?, plan_sha256(&plan)?);
    let reserved: Vec<&ObligationV1> = plan
        .obligations
        .iter()
        .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
        .collect();
    if let Ok(dir) = crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
        for name in proof::names_of(&File::from(dir))? {
            if let Some(case) = name.strip_suffix(".launch") {
                anyhow::ensure!(
                    reserved.iter().any(|slot| slot.case_id == case),
                    "UnsafeToResume: a launch tree for no reserved dedicated slot"
                );
            }
        }
    }
    let mut found = Vec::new();
    for slot in reserved {
        let case = slot.case_id.as_str();
        let started = read_started(campaign, uid, case)?;
        if let Some(started) = &started {
            anyhow::ensure!(
                started_is_own(started, case, &intent_sha256, &plan_digest),
                "DedicatedSlotStartedRecordForeign:{case}"
            );
        }
        let tree = tree_of(campaign, uid, parent, slot)?;
        let state = match (read_record(campaign, uid, case)?, started, tree) {
            (Some(record), None, Tree::Absent) if record.outcome == "blocked" => {
                SlotState::Recorded { launch: None }
            }
            (Some(record), Some(_), tree) if record.outcome != "blocked" => SlotState::Recorded {
                launch: match tree {
                    Tree::Complete(complete) => Some(*complete),
                    Tree::Absent | Tree::Partial(_) => None,
                },
            },
            (None, None, Tree::Absent) => SlotState::NotStarted,
            (None, Some(_), Tree::Absent) => SlotState::Prelaunch { tree_bytes: 0 },
            (None, Some(_), Tree::Partial(tree_bytes)) => SlotState::Prelaunch { tree_bytes },
            (None, Some(_), Tree::Complete(complete)) => {
                let (launch, intent) = *complete;
                SlotState::Interrupted { launch, intent }
            }
            _ => anyhow::bail!(
                "UnsafeToResume: dedicated slot {case} has contradictory started, terminal and launch records"
            ),
        };
        found.push((case.to_owned(), state));
    }
    Ok(found)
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

/// What `settle_pending` leaves: every reserved slot terminal, a slot still running (ask again next tick), or ownership that
/// must be kept.
#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    Terminal,
    Pending,
    OwnershipUnresolved(&'static str),
}

pub(crate) fn budget_of(slot: &ObligationV1) -> SlotBudget {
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

/// What the controller running the slots holds between ticks: the slot this process started, if one is running.
#[derive(Debug, Default)]
pub struct SlotProgress {
    running: Option<String>,
}

/// Advance the reserved dedicated slots by one bounded tick, in plan order, each run at most once. A slot is recorded started,
/// durably, before its backend is first polled; one this process did not start (a restart) is only ever settled from its own
/// records, never run again, and an unknown spend is charged its whole reservation. A slot that spends beyond its reservation
/// is recorded as failed with what it really spent (a reservation is a bound, not an allowance), never trimmed.
pub fn settle_pending(
    campaign: &File,
    uid: u32,
    intent: &crate::autotune::research::ResearchIntentV1,
    backend: &mut dyn SlotBackend,
    progress: &mut SlotProgress,
    fence: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<Settled> {
    let plan = ObligationPlanV1::for_intent(intent)?;
    let (intent_sha256, plan_digest) = (intent.digest()?, plan_sha256(&plan)?);
    for slot in plan
        .obligations
        .iter()
        .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
    {
        if read_record(campaign, uid, &slot.case_id)?.is_some() {
            continue;
        }
        let budget = budget_of(slot);
        let run = match read_started(campaign, uid, &slot.case_id)? {
            Some(started) => {
                anyhow::ensure!(
                    started_is_own(&started, &slot.case_id, &intent_sha256, &plan_digest),
                    "DedicatedSlotStartedRecordForeign:{}",
                    slot.case_id
                );
                if progress.running.as_deref() == Some(slot.case_id.as_str()) {
                    // This process started it, so in this boot: a record naming another boot is not its own.
                    anyhow::ensure!(
                        started.boot_id == crate::telemetry::identity::read_boot_id()?,
                        "DedicatedSlotStartedRecordForeign:{}",
                        slot.case_id
                    );
                    match backend.poll(&slot.case_id, budget, fence)? {
                        SlotPoll::Pending => return Ok(Settled::Pending),
                        SlotPoll::Finished(run) => run,
                    }
                } else {
                    match backend.settle_interrupted(&slot.case_id) {
                        // What an interrupted slot spent is not known from its own account: the whole reservation is charged.
                        SlotRun::Failed { code, spent } => SlotRun::Failed {
                            code,
                            spent: Spent {
                                active_seconds: spent.active_seconds.max(budget.active_seconds),
                                settlement_seconds: spent
                                    .settlement_seconds
                                    .max(budget.settlement_seconds),
                                evidence_bytes: spent.evidence_bytes,
                            },
                        },
                        SlotRun::Executed { spent, .. } => SlotRun::Failed {
                            code: "DedicatedSlotInterrupted",
                            spent,
                        },
                        other => other,
                    }
                }
            }
            None => match backend.blocked(&slot.case_id) {
                Some(code) => SlotRun::Blocked { code },
                None => {
                    let started = SlotStartedV1 {
                        record: STARTED.into(),
                        case_id: slot.case_id.clone(),
                        intent_sha256: intent_sha256.clone(),
                        plan_sha256: plan_digest.clone(),
                        boot_id: crate::telemetry::identity::read_boot_id()?,
                        started_unix: std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)?
                            .as_secs(),
                    };
                    write_new(
                        &dir_of(campaign, uid)?,
                        &started_name(&slot.case_id),
                        &serde_json::to_vec(&started)?,
                    )?;
                    progress.running = Some(slot.case_id.clone());
                    match backend.poll(&slot.case_id, budget, fence)? {
                        SlotPoll::Pending => return Ok(Settled::Pending),
                        SlotPoll::Finished(run) => run,
                    }
                }
            },
        };
        let was_started = read_started(campaign, uid, &slot.case_id)?.is_some();
        let (outcome, code, evidence_sha256, spent) = match run {
            SlotRun::OwnershipUnresolved { code } => return Ok(Settled::OwnershipUnresolved(code)),
            // A slot that started and then reports blocked may have run something: it is a failure charged its reservation.
            SlotRun::Blocked { code } if was_started => (
                "failed",
                code,
                None,
                Spent {
                    active_seconds: budget.active_seconds,
                    settlement_seconds: budget.settlement_seconds,
                    evidence_bytes: 0,
                },
            ),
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
        backend.recorded(&slot.case_id);
        progress.running = None;
    }
    Ok(Settled::Terminal)
}

/// The terminal record of a slot that recovery settled from its own journal through the independent witnesses after a restart
/// (`runtime::research_recovery`): it failed as interrupted, charged its whole reserved time (what it spent is not known from its
/// own account) and every byte its tree holds. It must have its own started record; an existing terminal record is kept.
pub(crate) fn seal_recovered(
    campaign: &File,
    uid: u32,
    intent: &crate::autotune::research::ResearchIntentV1,
    case_id: &str,
    evidence_bytes: u64,
    launched: bool,
) -> anyhow::Result<()> {
    if read_record(campaign, uid, case_id)?.is_some() {
        return Ok(());
    }
    let plan = ObligationPlanV1::for_intent(intent)?;
    let slot = plan
        .obligations
        .iter()
        .find(|slot| {
            slot.case_id == case_id && slot.disposition == ObligationDisposition::DedicatedLongSlot
        })
        .ok_or_else(|| anyhow::anyhow!("UnsafeToResume: no reserved dedicated slot {case_id}"))?;
    let (intent_sha256, plan_digest) = (intent.digest()?, plan_sha256(&plan)?);
    anyhow::ensure!(
        read_started(campaign, uid, case_id)?.is_some_and(|started| started_is_own(
            &started,
            case_id,
            &intent_sha256,
            &plan_digest
        )),
        "UnsafeToResume: a launched dedicated slot has no started record of its own"
    );
    let budget = budget_of(slot);
    let record = SlotRecordV1 {
        record: RECORD.into(),
        case_id: case_id.to_owned(),
        intent_sha256,
        outcome: "failed".into(),
        // A slot proven interrupted before its tree could launch anything is told apart from one whose launch was settled.
        code: if launched {
            "DedicatedSlotInterrupted"
        } else {
            "DedicatedSlotInterruptedBeforeLaunch"
        }
        .into(),
        evidence_sha256: None,
        spent: Spent {
            active_seconds: budget.active_seconds,
            settlement_seconds: budget.settlement_seconds,
            evidence_bytes,
        },
    };
    write_new(
        &dir_of(campaign, uid)?,
        &format!("{case_id}.json"),
        &serde_json::to_vec(&record)?,
    )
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
        .flat_map(|slot| {
            [
                format!("{}.json", slot.case_id),
                started_name(&slot.case_id),
                proof::launch_dir_name(&slot.case_id),
            ]
        })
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
        let (intent_sha256, plan_digest) = (parent.digest()?, plan_sha256(&plan)?);
        for slot in &plan.obligations {
            let started = read_started(campaign, uid, &slot.case_id)?;
            if started.as_ref().is_some_and(|started| {
                slot.disposition != ObligationDisposition::DedicatedLongSlot
                    || !started_is_own(started, &slot.case_id, &intent_sha256, &plan_digest)
            }) {
                return Ok(Some(format!("DedicatedSlotRecordForeign:{}", slot.case_id)));
            }
            let Some(record) = read_record(campaign, uid, &slot.case_id)? else {
                // A slot started and never settled still owns whatever it started: the campaign is not terminal.
                if started.is_some() {
                    return Ok(Some(format!("DedicatedSlotUnsettled:{}", slot.case_id)));
                }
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
            // What ran was recorded started before it ran, and what was blocked never started.
            if (record.outcome == "blocked") == started.is_some() {
                return Ok(Some(format!("DedicatedSlotStartUnbound:{}", slot.case_id)));
            }
            // What the record claims, joined to the slot's own launch tree: never the record's word alone.
            let first = started.as_ref().map(|started| started.started_unix);
            if let Some(problem) =
                proof::launch_problem(campaign, uid, parent, slot, &record, first)?
            {
                return Ok(Some(problem));
            }
        }
        if let Some(problem) = unexpected_entries(campaign, &plan)? {
            return Ok(Some(problem));
        }
        // Together the slots' trees (records included) stay inside what the plan reserved for them: the scientific cap never
        // counts them (`campaign_budget`), so this is where they are charged, once.
        let reserved: u64 = plan
            .obligations
            .iter()
            .filter(|slot| slot.disposition == ObligationDisposition::DedicatedLongSlot)
            .map(|slot| slot.reserved_evidence_bytes)
            .fold(0, u64::saturating_add);
        Ok(
            match crate::syscall::openat_dir_nofollow(campaign.as_fd(), DIR) {
                Ok(dir) => {
                    (crate::autotune::research::campaign_budget::tree_bytes(&File::from(dir))?
                        > reserved)
                        .then(|| "DedicatedSlotsEvidenceBytesExceeded".to_owned())
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            },
        )
    })();
    outcome.unwrap_or_else(|error| Some(format!("DedicatedSlotReplayFailed:{error:#}")))
}

#[path = "dedicated_slots_proof.rs"]
pub(crate) mod proof;

#[cfg(test)]
#[path = "dedicated_slots_tests.rs"]
mod tests;
