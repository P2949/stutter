//! The receipt a fault matrix leaves, and the independent consumer that decides whether it can stand for
//! PLAN G6 (failure and security: single-use tool tickets, no wrong target, bounded cancellation, fault
//! fixtures, root tokens settled, the other process intact).
//!
//! The benign faults are injected on the real machine by an operator and are not run here; the
//! destructive ones (`DESTRUCTIVE_CLASSES`) are never injected into the real game and are proven by
//! fixtures. What belongs offline is the contract: the classes a matrix must cover, a typed receipt, and
//! a verifier that accepts G6 only from a receipt, bound to this very binary, in which every benign
//! class has a physical pass and every destructive class a fixture pass. A fixture never stands for a
//! benign class, a physical case for a destructive class is refused, a failed case blocks, and nothing
//! is inferred from a class that is absent.
//! class that is absent.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[path = "fault_assembly.rs"]
pub(crate) mod assembly;
#[path = "dedicated_slots.rs"]
pub(crate) mod dedicated_slots;
#[path = "fault_plan_v2.rs"]
mod fault_plan_v2;
#[path = "fault_records.rs"]
pub(crate) mod records;
#[path = "fault_semantics.rs"]
pub(crate) mod semantics;

/// The fault classes a G6 matrix must cover: the benign ones exercised on the real machine, the destructive
/// ones (`DESTRUCTIVE_CLASSES`) by fixtures.
pub const REQUIRED_CLASSES: [&str; 10] = [
    "wrong_target_refused",
    "single_use_ticket_replay_refused",
    "launch_cancellation_bounded",
    "unresolved_launch_retains_ownership",
    "worker_death_tokens_settled",
    "settings_rollback_after_crash",
    "other_process_intact_after_action",
    "focus_interruption_cancels_and_restores",
    "worker_denial_restores_without_write",
    "gpu_health_halt_settles",
];

/// The classes whose injection into the real machine would itself be destructive (a worker killed with
/// tokens outstanding, a settings crash, a GPU hang): PLAN forbids running them against the real game, so
/// they are proven by fixtures and a physical case for one is refused. Every other class is benign and
/// needs a physical pass.
pub const DESTRUCTIVE_CLASSES: [&str; 3] = [
    "worker_death_tokens_settled",
    "settings_rollback_after_crash",
    "gpu_health_halt_settles",
];

use records::CANCEL_BOUND_SECONDS;

/// A campaign's frozen G6 execution obligations. These entries reserve work and name its
/// execution point; their presence never constitutes evidence that the point ran or passed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObligationPlanV1 {
    pub schema: u32,
    pub intent_sha256: String,
    pub boot_id: String,
    pub reserved_attempts: u32,
    pub reserved_active_seconds: u64,
    pub reserved_evidence_bytes: u64,
    pub reserved_settlement_seconds: u64,
    pub obligations: Vec<ObligationV1>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObligationV1 {
    pub case_id: String,
    pub prerequisite: String,
    pub execution_point: String,
    pub reserved_attempts: u32,
    pub reserved_active_seconds: u64,
    pub reserved_evidence_bytes: u64,
    pub reserved_settlement_seconds: u64,
    pub disposition: ObligationDisposition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObligationDisposition {
    ReuseEligibleStudy,
    DedicatedLongSlot,
    FixtureOnly,
    BlockedNoLongAttemptAuthorization,
    BlockedNoComparableLongWorkUnit,
    DeferredBudget,
}

const OBLIGATION_EVIDENCE_RESERVE_BYTES: u64 = assembly::MAX_RECORD;

impl ObligationPlanV1 {
    /// Deterministically derive the full obligation schedule from the admitted intent. The two
    /// dedicated game slots are non-scientific and therefore never enter the AB/BA study schedule.
    pub fn for_intent(intent: &super::ResearchIntentV1) -> anyhow::Result<Self> {
        let intent_sha256 = intent.digest()?;
        let v2 = fault_plan_v2::is_v2(intent)?;
        let long_seconds = intent.long_attempt_seconds.map(u64::from).unwrap_or(0);
        let long_authorized = intent.long_attempt_seconds.is_some();
        let comparable_long_unit = intent
            .long_work_unit
            .as_ref()
            .is_some_and(|unit| unit.validate().is_ok() && unit.scene.is_some());
        let enough_attempts = intent.max_attempts >= 2;
        let settlement_per_slot = CANCEL_BOUND_SECONDS;
        let slot_envelope = long_seconds.checked_add(settlement_per_slot);
        let enough_active = long_authorized
            && slot_envelope
                .and_then(|seconds| seconds.checked_mul(2 - u64::from(v2)))
                .is_some_and(|required| required <= u64::from(intent.max_active_seconds));
        let candidate_long_slots =
            long_authorized && comparable_long_unit && enough_attempts && enough_active;
        let evidence_slots =
            8 + u64::from(candidate_long_slots) * (2 - u64::from(v2)) + u64::from(v2);
        let enough_evidence =
            intent.max_evidence_bytes >= OBLIGATION_EVIDENCE_RESERVE_BYTES * evidence_slots;
        let dedicated_disposition = if !long_authorized {
            ObligationDisposition::BlockedNoLongAttemptAuthorization
        } else if !comparable_long_unit {
            ObligationDisposition::BlockedNoComparableLongWorkUnit
        } else if !enough_attempts || !enough_active || !enough_evidence {
            ObligationDisposition::DeferredBudget
        } else {
            ObligationDisposition::DedicatedLongSlot
        };
        let (native_disposition, native_active) = if v2 {
            fault_plan_v2::native_slot(intent, enough_evidence)
        } else {
            (dedicated_disposition, long_seconds)
        };
        let mut obligations = Vec::with_capacity(REQUIRED_CLASSES.len());
        for case_id in REQUIRED_CLASSES {
            let (prerequisite, execution_point, disposition, attempts, active, settlement) =
                match case_id {
                    "single_use_ticket_replay_refused" => (
                        "a genuine campaign launch ticket has been consumed",
                        "immediately after consumption at the same dispatcher fence",
                        ObligationDisposition::ReuseEligibleStudy,
                        0,
                        0,
                        0,
                    ),
                    "wrong_target_refused" => (
                        "an existing action study has a legitimately armed scope",
                        "before action application at the live authorization fence",
                        ObligationDisposition::ReuseEligibleStudy,
                        0,
                        0,
                        0,
                    ),
                    "launch_cancellation_bounded" => (
                        if v2 {
                            "an attested authorized native game launch is available"
                        } else {
                            "an attested CP-LONG provider and authorized long attempt are available"
                        },
                        "dedicated cancellation slot outside all scientific arms and retries",
                        native_disposition,
                        u32::from(native_disposition == ObligationDisposition::DedicatedLongSlot),
                        native_active,
                        if native_disposition == ObligationDisposition::DedicatedLongSlot {
                            CANCEL_BOUND_SECONDS
                        } else {
                            0
                        },
                    ),
                    "unresolved_launch_retains_ownership" => (
                        "an existing safe launch fence naturally reports an unresolved request",
                        "at the refused relaunch while the original started journal entry remains active",
                        ObligationDisposition::ReuseEligibleStudy,
                        0,
                        0,
                        0,
                    ),
                    "worker_death_tokens_settled"
                    | "settings_rollback_after_crash"
                    | "gpu_health_halt_settles" => (
                        "the named destructive fixture test is present in the exact-source test binary",
                        "offline fixture phase only; never injected into the real game or host",
                        ObligationDisposition::FixtureOnly,
                        0,
                        0,
                        0,
                    ),
                    "other_process_intact_after_action" => (
                        "an existing eligible action study has an attested bystander probe",
                        "immediately before and after the already-authorized action transaction",
                        ObligationDisposition::ReuseEligibleStudy,
                        0,
                        0,
                        0,
                    ),
                    "focus_interruption_cancels_and_restores" => (
                        "an attested isolated CP-LONG provider and authorized long attempt are available",
                        "dedicated focus-interruption slot outside all scientific arms and retries",
                        dedicated_disposition,
                        u32::from(
                            dedicated_disposition == ObligationDisposition::DedicatedLongSlot,
                        ),
                        if dedicated_disposition == ObligationDisposition::DedicatedLongSlot {
                            long_seconds
                        } else {
                            0
                        },
                        if dedicated_disposition == ObligationDisposition::DedicatedLongSlot {
                            CANCEL_BOUND_SECONDS
                        } else {
                            0
                        },
                    ),
                    "worker_denial_restores_without_write" => (
                        "an ordinary eligible worker request reaches the existing prewrite refusal path",
                        "during the existing action study before any token or system write",
                        ObligationDisposition::ReuseEligibleStudy,
                        0,
                        0,
                        0,
                    ),
                    _ => return Err(anyhow::anyhow!("unknown fault obligation class")),
                };
            let disposition = if !enough_evidence
                && !matches!(
                    disposition,
                    ObligationDisposition::BlockedNoLongAttemptAuthorization
                        | ObligationDisposition::BlockedNoComparableLongWorkUnit
                ) {
                ObligationDisposition::DeferredBudget
            } else {
                disposition
            };
            let reserve_evidence = match disposition {
                ObligationDisposition::FixtureOnly
                | ObligationDisposition::DedicatedLongSlot
                | ObligationDisposition::ReuseEligibleStudy => OBLIGATION_EVIDENCE_RESERVE_BYTES,
                ObligationDisposition::BlockedNoLongAttemptAuthorization
                | ObligationDisposition::BlockedNoComparableLongWorkUnit
                | ObligationDisposition::DeferredBudget => 0,
            };
            obligations.push(ObligationV1 {
                case_id: case_id.to_owned(),
                prerequisite: prerequisite.to_owned(),
                execution_point: execution_point.to_owned(),
                reserved_attempts: attempts,
                reserved_active_seconds: active,
                reserved_evidence_bytes: reserve_evidence,
                reserved_settlement_seconds: settlement,
                disposition,
            });
        }
        let plan = Self {
            schema: 1 + u32::from(v2),
            intent_sha256,
            boot_id: intent.boot_id.clone(),
            reserved_attempts: obligations.iter().map(|one| one.reserved_attempts).sum(),
            reserved_active_seconds: obligations
                .iter()
                .map(|one| one.reserved_active_seconds)
                .sum(),
            reserved_evidence_bytes: obligations
                .iter()
                .map(|one| one.reserved_evidence_bytes)
                .sum(),
            reserved_settlement_seconds: obligations
                .iter()
                .map(|one| one.reserved_settlement_seconds)
                .sum(),
            obligations,
        };
        Ok(plan)
    }

    pub fn scientific_attempt_limit(&self, intent: &super::ResearchIntentV1) -> u32 {
        intent.max_attempts.saturating_sub(self.reserved_attempts)
    }

    pub fn scientific_active_seconds(&self, intent: &super::ResearchIntentV1) -> u32 {
        u64::from(intent.max_active_seconds)
            .saturating_sub(
                self.reserved_active_seconds
                    .saturating_add(self.reserved_settlement_seconds),
            )
            .min(u64::from(u32::MAX)) as u32
    }

    pub fn scientific_evidence_bytes(&self, intent: &super::ResearchIntentV1) -> u64 {
        intent
            .max_evidence_bytes
            .saturating_sub(self.reserved_evidence_bytes)
    }
}

/// The fixture that injects each destructive fault, by the name of its test: a worker killed with tokens outstanding, a
/// settings crash and a GPU reset, each against a fixture and never against the real game. A fixture case in a receipt
/// stands for its class only because one of these tests passes against the binary; a test pins that these tests exist, so the
/// mapping cannot name a fixture that was renamed or removed.
pub const FIXTURE_TESTS: [(&str, &str); 3] = [
    (
        "worker_death_tokens_settled",
        "a_worker_that_dies_after_the_prepare_is_an_error_with_the_token_already_journaled",
    ),
    (
        "settings_rollback_after_crash",
        "a_hook_recovers_every_arm_that_a_crash_left_edited",
    ),
    (
        "gpu_health_halt_settles",
        "a_gpu_reset_stops_the_whole_campaign_and_nothing_launches_again",
    ),
];

/// A receipt older than this no longer describes the binary that is deployed.
pub const MAX_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// A simulated fault in a test: proves the code's handling, not the machine's.
    Fixture,
    /// A fault injected into the real system by an operator.
    Physical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Passed,
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultCase {
    pub class: String,
    pub mode: Mode,
    pub outcome: Outcome,
    /// SHA-256 (hex) of the raw record of the injection (the log or capture), so the case can be
    /// re-checked against it.
    pub evidence_sha256: String,
    pub observed_unix: u64,
    /// The exact attempt and launch request a benign case was observed in, read from its verified record. Destructive fixture cases
    /// are not tied to an attempt and carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<AttemptRef>,
}

/// Where a benign case was observed: the child study, the schedule slot and try, and the durable launch request it names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptRef {
    pub funnel_study_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_index: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch_request_sha256: Option<String>,
}

/// The campaign a receipt was assembled for: its frozen intent, its boot and the obligation plan frozen from that intent. A matrix is
/// read only for the campaign it names, so another campaign's receipt for the same binary can never fill in this one's cases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CampaignBinding {
    pub intent_sha256: String,
    pub boot_id: String,
    pub obligation_plan_sha256: String,
}

impl CampaignBinding {
    pub fn of(intent: &super::ResearchIntentV1) -> anyhow::Result<Self> {
        let plan = ObligationPlanV1::for_intent(intent)?;
        Ok(Self {
            intent_sha256: intent.digest()?,
            boot_id: intent.boot_id.clone(),
            obligation_plan_sha256: stutter_core::hash::sha256_hex(&serde_json::to_vec(&plan)?),
        })
    }

    /// The name prefix of this campaign's receipts beside the study root, which other campaigns' never share.
    pub fn file_prefix(&self) -> String {
        format!(
            "fault-matrix-{}-",
            self.intent_sha256.get(..16).unwrap_or("invalid")
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FaultMatrixReceipt {
    pub schema: u32,
    /// The Stutter binary the faults were injected into.
    pub binary_sha256: String,
    /// The campaign the receipt is for. A receipt without one, or of the earlier schema, qualifies nothing.
    #[serde(default)]
    pub campaign: Option<CampaignBinding>,
    pub captured_unix: u64,
    pub cases: Vec<FaultCase>,
}

fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Why a receipt cannot stand for G6, or `Ok`.
pub fn attested(
    receipt: &FaultMatrixReceipt,
    own_binary_sha256: &str,
    now: u64,
    campaign: &CampaignBinding,
) -> Result<(), &'static str> {
    if receipt.schema != 2 {
        return Err("FaultMatrixSchemaUnsupported");
    }
    if receipt.binary_sha256 != own_binary_sha256 {
        return Err("FaultMatrixForAnotherBinary");
    }
    if receipt.campaign.as_ref() != Some(campaign) {
        return Err("FaultMatrixForAnotherCampaign");
    }
    if receipt.captured_unix > now.saturating_add(60)
        || now.saturating_sub(receipt.captured_unix) > MAX_AGE_SECONDS
    {
        return Err("FaultMatrixNotFresh");
    }
    if receipt
        .cases
        .iter()
        .any(|case| case.outcome == Outcome::Failed)
    {
        return Err("FaultCaseFailed");
    }
    if receipt.cases.len() != REQUIRED_CLASSES.len() {
        return Err("FaultClassMissingOrDuplicated");
    }
    for class in REQUIRED_CLASSES {
        let mut cases = receipt.cases.iter().filter(|case| case.class == class);
        let (Some(case), None) = (cases.next(), cases.next()) else {
            return Err("FaultClassMissingOrDuplicated");
        };
        if DESTRUCTIVE_CLASSES.contains(&class) {
            if case.mode == Mode::Physical {
                return Err("DestructiveFaultInjectedPhysically");
            }
        } else if case.mode != Mode::Physical {
            return Err("FaultClassOnlyFixtureTested");
        } else if case.attempt.is_none() {
            return Err("FaultCaseWithoutAttemptBinding");
        }
        if !is_digest(&case.evidence_sha256) {
            return Err("FaultCaseWithoutEvidence");
        }
        if case.observed_unix > receipt.captured_unix {
            return Err("FaultCaseAfterReceipt");
        }
        if now.saturating_sub(case.observed_unix) > MAX_AGE_SECONDS {
            return Err("FaultCaseNotFresh");
        }
    }
    Ok(())
}

/// The newest `fault-matrix-*.json` in a study directory, if one is there and readable.
pub fn read_latest(
    study: &Path,
    campaign: &CampaignBinding,
) -> super::newest_record::Newest<FaultMatrixReceipt> {
    use super::newest_record::Newest;
    let stamp = |receipt: &FaultMatrixReceipt| receipt.captured_unix;
    // Only this campaign's own receipts beside the study root; after finalization, the one copy the campaign indexed (which is still
    // checked against the campaign it names).
    match super::newest_record::newest(study, &campaign.file_prefix(), stamp) {
        Newest::None => super::newest_record::newest(study, "fault-matrix-indexed", stamp),
        found => found,
    }
}

/// The directory beside a receipt that holds the raw record each case names, one file per case called
/// `<evidence_sha256>.json`.
pub const EVIDENCE_DIR: &str = "fault-evidence";
const MAX_EVIDENCE_BYTES: u64 = assembly::MAX_RECORD;

/// Every required case's named record is really there: a regular file (not a link) whose bytes hash to
/// the digest, that says it is this class, in this mode, with this outcome, for this binary, and that is
/// not shared with another case. Missing, modified, duplicated or misclassified evidence is refused.
pub fn artifacts_verified(receipt: &FaultMatrixReceipt, study: &Path) -> Result<(), &'static str> {
    let dir = study.join(EVIDENCE_DIR);
    let folder = match crate::syscall::open_dir_no_symlinks(&dir) {
        Ok(fd) => std::fs::File::from(fd),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err("FaultEvidenceMissing");
        }
        Err(_) => return Err("FaultEvidenceUnusable"),
    };
    let mut seen = std::collections::BTreeSet::new();
    for class in REQUIRED_CLASSES {
        let Some(case) = receipt.cases.iter().find(|case| case.class == class) else {
            return Err("FaultClassMissingOrDuplicated");
        };
        if !seen.insert(case.evidence_sha256.as_str()) {
            return Err("FaultEvidenceShared");
        }
        let name = format!("{}.json", case.evidence_sha256);
        let file = match crate::syscall::openat_nofollow(std::os::fd::AsFd::as_fd(&folder), &name) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("FaultEvidenceMissing");
            }
            Err(_) => return Err("FaultEvidenceUnusable"),
        };
        let meta = file.metadata().map_err(|_| "FaultEvidenceUnusable")?;
        if !meta.is_file() || meta.len() > MAX_EVIDENCE_BYTES {
            return Err("FaultEvidenceUnusable");
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_EVIDENCE_BYTES + 1),
            &mut bytes,
        )
        .map_err(|_| "FaultEvidenceUnusable")?;
        if stutter_core::hash::sha256_hex(&bytes) != case.evidence_sha256 {
            return Err("FaultEvidenceModified");
        }
        let record: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "FaultEvidenceUnusable")?;
        let mode = match case.mode {
            Mode::Fixture => "fixture",
            Mode::Physical => "physical",
        };
        let outcome = match case.outcome {
            Outcome::Passed => "passed",
            Outcome::Failed => "failed",
        };
        if record["class"] != class
            || record["mode"] != mode
            || record["outcome"] != outcome
            || record["binary_sha256"] != receipt.binary_sha256
        {
            return Err("FaultEvidenceMisclassified");
        }
        if case.mode == Mode::Physical && case.outcome == Outcome::Passed {
            semantics::reconstructed(class, &record)?;
        }
    }
    Ok(())
}

/// The two directories a G6 verification reads. The receipt and its evidence live under `receipt` (the global study root while the
/// campaign runs, its `indexed` copy afterwards); the campaign's planned child studies stay where the campaign created them, under
/// `original`, the configured study root. They are different places after indexing and must never be assumed equal.
#[derive(Clone, Copy)]
pub struct Roots<'a> {
    pub receipt: &'a Path,
    pub original: &'a Path,
}

/// The final verifier's own repetition of the original join. For every physical, passing, launch-bound case the raw record is read
/// back (its bytes were already hashed by `artifacts_verified`) and its account of the attempt it came from is joined again, from
/// the campaign's own frozen intent, to the child study that campaign planned: that study's private intent, immutable schedule,
/// durable launch request and journal outcome, and the exact `AttemptRef` the receipt claims. Bytes that hash correctly and read
/// plausibly are not their own provenance.
fn campaign_join_verified(
    receipt: &FaultMatrixReceipt,
    roots: Roots<'_>,
    parent: &super::ResearchIntentV1,
) -> Result<(), &'static str> {
    let launch_bound = |case: &&FaultCase| {
        case.mode == Mode::Physical
            && case.outcome == Outcome::Passed
            && assembly::is_launch_bound(&case.class)
    };
    let Some(first) = receipt.cases.iter().find(launch_bound) else {
        return Ok(());
    };
    let _ = first;
    // The campaign's own directory, named by the verified parent digest, owns the child studies it planned.
    let campaign_studies = roots
        .original
        .join(
            parent
                .digest()
                .map_err(|_| "FaultEvidenceNotFromTheCampaign")?
                .get(..16)
                .ok_or("FaultEvidenceNotFromTheCampaign")?,
        )
        .join("studies");
    let folder = std::fs::File::from(
        crate::syscall::open_dir_no_symlinks(&roots.receipt.join(EVIDENCE_DIR))
            .map_err(|_| "FaultEvidenceUnusable")?,
    );
    for case in receipt.cases.iter().filter(launch_bound) {
        let claimed = case
            .attempt
            .as_ref()
            .ok_or("FaultEvidenceNotFromTheCampaign")?;
        let child = campaign_studies.join(
            claimed
                .funnel_study_sha256
                .get(..16)
                .ok_or("FaultEvidenceNotFromTheCampaign")?,
        );
        let file = crate::syscall::openat_nofollow(
            std::os::fd::AsFd::as_fd(&folder),
            &format!("{}.json", case.evidence_sha256),
        )
        .map_err(|_| "FaultEvidenceUnusable")?;
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(
            &mut std::io::Read::take(file, MAX_EVIDENCE_BYTES + 1),
            &mut bytes,
        )
        .map_err(|_| "FaultEvidenceUnusable")?;
        let record: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| "FaultEvidenceUnusable")?;
        let probe = child.join("probe");
        if assembly::attempt_ref(&probe, &record["detail"], parent).as_ref() != Some(claimed)
            || !assembly::launch_binding_in(&child, &case.class, &record["detail"])
        {
            return Err("FaultEvidenceNotFromTheCampaign");
        }
    }
    Ok(())
}

/// G6's status from the study directory: `Ok` when the newest receipt attests, otherwise the typed
/// reason (`NoFaultMatrixReceipt` when there is none).
pub fn gate_status(
    roots: Roots<'_>,
    own_binary_sha256: &str,
    now: u64,
    parent: &super::ResearchIntentV1,
) -> Result<(), &'static str> {
    let campaign = CampaignBinding::of(parent).map_err(|_| "NoFaultMatrixReceipt")?;
    status_of(
        roots.receipt,
        own_binary_sha256,
        now,
        &campaign,
        Some((roots.original, parent)),
    )
}

/// The selection and structural checks without the campaign join, for tests whose records are not from a real campaign.
#[cfg(test)]
pub(super) fn gate_status_structure(
    study: &Path,
    own_binary_sha256: &str,
    now: u64,
    campaign: &CampaignBinding,
) -> Result<(), &'static str> {
    status_of(study, own_binary_sha256, now, campaign, None)
}

fn status_of(
    study: &Path,
    own_binary_sha256: &str,
    now: u64,
    campaign: &CampaignBinding,
    join: Option<(&Path, &super::ResearchIntentV1)>,
) -> Result<(), &'static str> {
    use super::newest_record::Newest;
    match read_latest(study, campaign) {
        Newest::None => Err("NoFaultMatrixReceipt"),
        Newest::Invalid => Err("FaultMatrixInvalid"),
        Newest::Found(receipt) => {
            attested(&receipt, own_binary_sha256, now, campaign)?;
            artifacts_verified(&receipt, study)?;
            if let Some((original, parent)) = join {
                campaign_join_verified(
                    &receipt,
                    Roots {
                        receipt: study,
                        original,
                    },
                    parent,
                )?;
            }
            Ok(())
        }
    }
}

#[path = "fault_fixtures.rs"]
pub(crate) mod fault_fixtures;

#[path = "evidence_index.rs"]
pub(crate) mod evidence_index;

#[cfg(test)]
#[path = "fault_matrix_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "fault_join_tests.rs"]
mod join_tests;
