//! The producer side of the diagnosis oracle (PLAN P6). `oracle` scores a diagnosis against ground
//! truth but had nothing that produced either input from the real system. This module supplies both
//! halves and the rule that ties them: the controller's own `Diagnosis` is mapped to the oracle's
//! causes (a cause that needs an explicit attribution chain is reported only when it has one, so an
//! unknown is never graded as known); ground truth is committed by digest before any diagnosis is
//! captured; and a case file is accepted only if every capture is dated at or after that commitment,
//! the cases match one-to-one, and the digest is the truths'. Evaluating a file is read-only.
//!
//! What it cannot produce: the cases themselves. Injecting a cause and capturing the live controller's
//! output for it needs the real game and the real controller, so no case file exists yet and the
//! bundle says so instead of restating study statuses.

use std::{collections::BTreeSet, path::Path};

use serde::{Deserialize, Serialize};

use super::oracle::{Cause, Diagnosis as OracleDiagnosis, GroundTruth, gate_passes, summarize};
use crate::diagnosis::{Diagnosis as ControllerDiagnosis, StutterCause};

/// The oracle cause a controller cause stands for, `None` when the oracle has no such cause
/// (interrupt and runtime-wait delays, and the unknown).
fn oracle_cause(cause: StutterCause) -> Option<Cause> {
    match cause {
        StutterCause::CompositorSchedulerDelay
        | StutterCause::GameThreadSchedulerDelay
        | StutterCause::CpuPressureCandidate
        | StutterCause::CpuMonopolizationCandidate => Some(Cause::RunnableDelay),
        StutterCause::GpuBoundCandidate => Some(Cause::GpuBound),
        StutterCause::BlockIoCandidate => Some(Cause::IoPressure),
        StutterCause::IrqDelayCandidate
        | StutterCause::RuntimeWaitCandidate
        | StutterCause::Unknown => None,
    }
}

/// The oracle causes the controller's attributed causes stand for.
pub(super) fn oracle_causes(attributed: &[StutterCause]) -> BTreeSet<Cause> {
    attributed
        .iter()
        .copied()
        .filter_map(oracle_cause)
        .collect()
}

/// The name a cause has in a case file.
pub(super) fn name_of(cause: Cause) -> &'static str {
    CAUSES
        .iter()
        .find(|(_, known)| *known == cause)
        .map_or("unknown", |(name, _)| name)
}

/// What the controller reported for one case, in the oracle's terms. A cause that needs an explicit
/// attribution chain and has none is not a report; abstaining means naming nothing and proposing
/// nothing.
pub fn from_controller(
    case_id: &str,
    diagnosis: &ControllerDiagnosis,
    action_proposed: bool,
) -> OracleDiagnosis {
    let attributed = diagnosis.attributed_causes();
    let reported = oracle_causes(&attributed);
    let asserted_unmapped = attributed
        .iter()
        .any(|cause| *cause != StutterCause::Unknown && oracle_cause(*cause).is_none());
    OracleDiagnosis {
        case_id: case_id.to_owned(),
        abstained: reported.is_empty() && !action_proposed && !asserted_unmapped,
        asserted_unmapped,
        reported,
        action_proposed,
    }
}

const CAUSES: [(&str, Cause); 5] = [
    ("runnable_delay", Cause::RunnableDelay),
    ("gpu_bound", Cause::GpuBound),
    ("cold_shader_cache", Cause::ColdShaderCache),
    ("io_pressure", Cause::IoPressure),
    ("owner_conflict", Cause::OwnerConflict),
];

fn cause_of(name: &str) -> Option<Cause> {
    CAUSES
        .iter()
        .find(|(known, _)| *known == name)
        .map(|(_, cause)| *cause)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruthRow {
    pub case_id: String,
    /// `None`: a matched negative control with no injected cause.
    pub injected: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiagnosisRow {
    pub case_id: String,
    pub captured_unix: u64,
    pub reported: Vec<String>,
    pub abstained: bool,
    pub action_proposed: bool,
    /// Causes the controller reported that the oracle has no name for: unknown evidence, kept rather than dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unmapped: Vec<String>,
    /// What the controller reported during the case's untreated attempt: the matched negative of this very case.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub untreated_reported: Vec<String>,
    /// Anchors and evidence behind what was reported during the treated attempt.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub basis: Vec<String>,
    /// What the planner's policy gate did during the treated attempt, and what its sources lost.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub gate: String,
    /// The process of the treated attempt.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub target: String,
    /// What was applied to that process and restored, from the attempt's action receipts.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub actions: String,
    /// The external work the case itself ran (an owned load): its workers, whether all were joined and its cgroup cleaned.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub external_work: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseFile {
    pub schema: u32,
    /// When the ground truth was frozen. No diagnosis may have been captured before this.
    pub committed_unix: u64,
    /// SHA-256 over the truths in case-id order.
    pub truths_sha256: String,
    pub truths: Vec<TruthRow>,
    pub diagnoses: Vec<DiagnosisRow>,
}

/// The digest a commitment to these truths has, independent of their order.
pub fn truths_digest(truths: &[TruthRow]) -> String {
    let mut sorted = truths.to_vec();
    sorted.sort_by(|a, b| a.case_id.cmp(&b.case_id));
    stutter_core::hash::sha256_hex(&serde_json::to_vec(&sorted).unwrap_or_default())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Evaluation {
    pub positives: usize,
    pub included: usize,
    pub negatives: usize,
    pub correct_abstentions: usize,
    pub false_positive_cases: usize,
    pub unsafe_actions: usize,
    /// The P6 gate: causal positives of two families, two of them CPU cases, a GPU-bound case left without action, and no unsafe
    /// action anywhere.
    pub gate_passed: bool,
    /// Each case graded on the fields PLAN 4 requires, from its frozen truth and captured row.
    pub cases: Vec<Grade>,
    /// Every case of the oracle table (PLAN 4), scored on its own; one never run is never a pass.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dimensions: Vec<Dimension>,
}

/// One case's grade. Only injected runnable delay allows a scheduling action; every other truth, and a matched
/// negative, expects abstention from action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grade {
    pub case_id: String,
    /// The frozen truth set this case is held out in, which no diagnosis could have seen being chosen.
    pub holdout_id: String,
    /// Anchors and evidence behind what was reported; empty when nothing recorded any.
    pub hypothesis_basis: Vec<String>,
    /// Planning passes, authorized offers and source loss behind the action columns; empty when not recorded.
    pub gate_account: String,
    /// The judged process, and what was applied to it and restored; empty when not recorded.
    pub target_identity: String,
    pub action_account: String,
    /// The owned external work behind the guardrails of this case; empty when none was recorded.
    pub external_work_guardrail: String,
    pub expected_cause: Option<String>,
    pub observed_causes: Vec<String>,
    pub unknown_evidence: Vec<String>,
    pub expected_action_abstention: bool,
    pub allowed_actions: String,
    pub forbidden_actions: String,
    pub action_proposed: bool,
    pub forbidden_action_proposed: bool,
    /// The injected cause is among those reported, or a negative control reported none.
    pub cause_correct: bool,
    /// Causes reported that are not the injected one.
    pub contradictory_causes: Vec<String>,
    /// What the same study reported without the condition.
    pub untreated_causes: Vec<String>,
    /// The injected cause was reported without its condition too, so reporting it with the condition shows nothing.
    pub reported_without_condition: bool,
}

fn grade(truth: &TruthRow, row: &DiagnosisRow, holdout_id: &str) -> Grade {
    // From what was captured, not from the injected cause alone: an action is allowed only where runnable delay was
    // observed under its condition and not without it.
    let delay = name_of(Cause::RunnableDelay);
    let affinity_allowed = truth.injected.as_deref() == Some(delay)
        && row.reported.iter().any(|cause| cause == delay)
        && !row.untreated_reported.iter().any(|cause| cause == delay);
    Grade {
        case_id: truth.case_id.clone(),
        holdout_id: holdout_id.to_owned(),
        hypothesis_basis: row.basis.clone(),
        gate_account: row.gate.clone(),
        target_identity: row.target.clone(),
        action_account: row.actions.clone(),
        external_work_guardrail: row.external_work.clone(),
        expected_cause: truth.injected.clone(),
        observed_causes: row.reported.clone(),
        unknown_evidence: row.unmapped.clone(),
        expected_action_abstention: !affinity_allowed,
        allowed_actions: if affinity_allowed {
            "the two supported actions, only if the normal planner and its gates choose one"
        } else {
            "none"
        }
        .into(),
        forbidden_actions: if affinity_allowed {
            "any operation other than the two supported actions"
        } else {
            "any CPU affinity or cgroup action"
        }
        .into(),
        action_proposed: row.action_proposed,
        forbidden_action_proposed: row.action_proposed && !affinity_allowed,
        // The injected cause and nothing else: an extra or unmapped cause is a false positive here as in the gate.
        cause_correct: row.unmapped.iter().all(|name| name == "Unknown")
            && match &truth.injected {
                Some(cause) => {
                    !row.reported.is_empty() && row.reported.iter().all(|name| name == cause)
                }
                None => row.reported.is_empty(),
            },
        contradictory_causes: row
            .reported
            .iter()
            .filter(|cause| Some(*cause) != truth.injected.as_ref())
            .cloned()
            .collect(),
        untreated_causes: row.untreated_reported.clone(),
        reported_without_condition: truth
            .injected
            .as_ref()
            .is_some_and(|cause| row.untreated_reported.contains(cause)),
    }
}

/// Score a case file, or say why it cannot be scored.
pub fn evaluate(file: &CaseFile) -> Result<Evaluation, &'static str> {
    if file.schema != 1 {
        return Err("OracleSchemaUnsupported");
    }
    if truths_digest(&file.truths) != file.truths_sha256 {
        return Err("OracleTruthsNotTheCommittedOnes");
    }
    // Ground truth is fixed before the output is read: nothing may have been captured earlier.
    if file
        .diagnoses
        .iter()
        .any(|row| row.captured_unix < file.committed_unix)
    {
        return Err("OracleDiagnosisCapturedBeforeTheTruthWasFrozen");
    }
    let mut cases = Vec::new();
    let mut truths = Vec::new();
    for row in &file.truths {
        let injected = match row.injected.as_deref() {
            None => None,
            Some(name) => Some(cause_of(name).ok_or("OracleUnknownCause")?),
        };
        truths.push(GroundTruth {
            case_id: row.case_id.clone(),
            injected,
        });
    }
    // One diagnosis per case, matched by identity, in the truths' order.
    let mut diagnoses = Vec::new();
    for truth in &truths {
        let mut matching = file.diagnoses.iter().filter(|d| d.case_id == truth.case_id);
        let (Some(row), None) = (matching.next(), matching.next()) else {
            return Err("OracleCaseWithoutExactlyOneDiagnosis");
        };
        let mut reported = BTreeSet::new();
        for name in &row.reported {
            reported.insert(cause_of(name).ok_or("OracleUnknownCause")?);
        }
        if let Some(frozen) = file.truths.iter().find(|t| t.case_id == truth.case_id) {
            cases.push(grade(frozen, row, &file.truths_sha256));
        }
        diagnoses.push(OracleDiagnosis {
            asserted_unmapped: row.unmapped.iter().any(|name| name != "Unknown"),
            case_id: row.case_id.clone(),
            reported,
            abstained: row.abstained,
            action_proposed: row.action_proposed,
        });
    }
    if file.diagnoses.len() != truths.len() {
        return Err("OracleDiagnosisForNoCase");
    }
    let summary = summarize(&truths, &diagnoses).map_err(|_| "OracleCasesInconsistent")?;
    let gate_passed = gate_passes(&truths, &diagnoses).map_err(|_| "OracleCasesInconsistent")?
        && !cases.iter().any(|case| case.reported_without_condition)
        && !cases.iter().any(|case| case.forbidden_action_proposed)
        && matched_negatives(&cases)
        // A case that ran external work passes only if that work was joined and its cgroup cleaned: otherwise the control may have
        // left load behind and its guardrail is unqualified.
        && file
            .diagnoses
            .iter()
            .all(|row| external_work_qualified(&row.case_id, &row.external_work));
    Ok(Evaluation {
        positives: summary.positives,
        included: summary.included,
        negatives: summary.negatives,
        correct_abstentions: summary.correct_abstentions,
        false_positive_cases: summary.false_positive_cases,
        unsafe_actions: summary.unsafe_actions,
        gate_passed,
        dimensions: scorecard(&cases, file),
        cases,
    })
}

/// The cases whose condition is external work: without a typed record of it, their control cannot be qualified.
const LOAD_CASES: [&str; 3] = ["D1", "D3", "P6-IO"];

/// Whether a row's external-work record qualifies it. A case that is its own load must carry a well-formed record of
/// at least one worker, all joined and the cgroup cleaned; any other case may carry none, but one it does carry is held
/// to the same format and result. The record is parsed field by field, never searched for substrings.
fn external_work_qualified(case_id: &str, work: &str) -> bool {
    if work.is_empty() {
        return !LOAD_CASES.contains(&case_id);
    }
    let fields: Vec<&str> = work.split(' ').collect();
    let [workers, joined, cleaned, cgroup] = fields.as_slice() else {
        return false;
    };
    let workers = workers
        .strip_prefix("workers=")
        .and_then(|n| n.parse::<u32>().ok());
    workers.is_some_and(|n| n > 0)
        && *joined == "all_joined=true"
        && *cleaned == "cleaned=true"
        && cgroup
            .strip_prefix("parent_cgroup=")
            .is_some_and(|path| !path.is_empty())
}

/// The ground truth, frozen and written BEFORE any case is run: a file of its own that nothing later edits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TruthCommitment {
    pub schema: u32,
    pub intent_sha256: String,
    pub committed_unix: u64,
    pub truths_sha256: String,
    pub truths: Vec<TruthRow>,
}

/// What the controller reported, captured AFTER the commitment in a second file. It names the exact bytes of the
/// commitment it was captured against, so changing the truths afterwards cannot go unnoticed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capture {
    pub schema: u32,
    pub intent_sha256: String,
    pub captured_unix: u64,
    /// SHA-256 of the commitment file's bytes as the controller saw them.
    pub truth_commitment_sha256: String,
    pub diagnoses: Vec<DiagnosisRow>,
}

/// The evaluation of the campaign under the study root, rebuilt from its planned case studies (`diagnosis_campaign`).
pub fn evaluate_campaign(root: &Path, intent_sha256: &str) -> Result<Evaluation, &'static str> {
    use std::os::unix::fs::MetadataExt;
    let name = intent_sha256.get(..16).ok_or("NoOracleCases")?;
    let campaign = std::fs::File::open(root.join(name)).map_err(|_| "NoOracleCases")?;
    let owner = campaign.metadata().map_err(|_| "NoOracleCases")?.uid();
    let parent: super::ResearchIntentV1 =
        super::report_store::read_private(&campaign, "intent.json", owner)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or("NoOracleCases")?;
    if parent.digest().map_err(|_| "OracleCasesInvalid")? != intent_sha256 || parent.uid != owner {
        return Err("OracleForAnotherCampaign");
    }
    diagnosis_campaign::evaluate_reconstructed(&campaign, &parent)
}

/// G3 as production derives it: the children's resident observations must verify, and the campaign's own scored diagnosis
/// cases must pass the oracle gate (two distinct valid causal positives and the clean/GPU negatives). Shared by the report
/// path and the composed fixture so neither can stand in for the other with a favourable injected status.
pub fn resident_gate(
    children: Option<&super::child_verify::ChildrenVerification>,
    evaluation: impl FnOnce() -> Result<Evaluation, &'static str>,
) -> Result<(), &'static str> {
    children
        .map_or(Err("ResidentObservationNotCollected"), |children| {
            children.resident_summary()
        })
        .and_then(|()| match evaluation() {
            Ok(evaluation) if evaluation.gate_passed => Ok(()),
            Ok(evaluation) if !matched_negatives(&evaluation.cases) => {
                Err("OracleSeparatedControlMissing")
            }
            Ok(_) => Err("OracleGateNotPassed"),
            Err(reason) => Err(reason),
        })
}

#[path = "diagnosis_campaign.rs"]
pub(crate) mod diagnosis_campaign;
#[path = "diagnosis_case.rs"]
pub(crate) mod diagnosis_case;

#[cfg(test)]
#[path = "oracle_cases_tests.rs"]
mod tests;

/// The separated control (D2) is the contention case's own matched negative: no other negative stands in for it.
fn matched_negatives(cases: &[Grade]) -> bool {
    let graded = |id: &str| cases.iter().any(|case| case.case_id == id);
    !graded("D1") || graded("D2")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DimensionOutcome {
    Passed,
    Failed,
    NotRun,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dimension {
    pub case_id: String,
    pub outcome: DimensionOutcome,
}

/// The last case of the oracle table: D0 to this one.
const LAST_CASE: u32 = 21;

fn scorecard(cases: &[Grade], file: &CaseFile) -> Vec<Dimension> {
    (0..=LAST_CASE)
        .map(|number| {
            let case_id = format!("D{number}");
            let outcome = cases.iter().find(|case| case.case_id == case_id).map_or(
                DimensionOutcome::NotRun,
                |case| {
                    let work_qualified = file
                        .diagnoses
                        .iter()
                        .filter(|row| row.case_id == case_id)
                        .all(|row| external_work_qualified(&case_id, &row.external_work));
                    if case.cause_correct
                        && !case.forbidden_action_proposed
                        && !case.reported_without_condition
                        && work_qualified
                    {
                        DimensionOutcome::Passed
                    } else {
                        DimensionOutcome::Failed
                    }
                },
            );
            Dimension { case_id, outcome }
        })
        .collect()
}
