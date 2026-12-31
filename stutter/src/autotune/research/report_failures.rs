//! The failed attempts a campaign report accounts for, each with PLAN.md's own failure code when the attempt's code has
//! one, so that a reader can tell why attempts did not complete without opening the private journal.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    super::{AttemptOutcome, AttemptRecord},
    ResearchReportV1,
};

/// Reports sealed before the failure list existed carry this version and no list.
const BEFORE_FAILURES: u32 = 2;
pub(crate) const SCHEMA_VERSION: u32 = 3;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailedAttemptV1 {
    pub slot_index: u32,
    pub attempt: u8,
    pub code: String,
    /// PLAN.md's name for the failure; absent when the plan has none for this code.
    pub failure_code: Option<String>,
}

pub(crate) fn plan_code(code: &str) -> Option<String> {
    super::super::final_bundle::plan_failure_code(code).map(str::to_owned)
}

pub(crate) fn failed(records: &[AttemptRecord]) -> Vec<FailedAttemptV1> {
    records
        .iter()
        .filter_map(|record| match &record.outcome {
            AttemptOutcome::Completed { .. } => None,
            AttemptOutcome::Failed { code } | AttemptOutcome::ClassifiedFailure { code, .. } => {
                Some(FailedAttemptV1 {
                    slot_index: record.slot.index,
                    attempt: record.slot.attempt,
                    code: code.clone(),
                    failure_code: plan_code(code),
                })
            }
        })
        .collect()
}

/// Every failure and blocker code a campaign bundle accounts for, with PLAN.md's name for it: the sealed attempts of
/// the flat report and of each child report, each study's stated reason, and the gate blockers of the verdict. A
/// reason may carry free text after its code, so only a leading token shaped like one of this program's codes is taken.
pub(crate) fn bundle_codes(
    report: &Value,
    child_rows: &[Value],
    studies: &[&Value],
    verdict: &Value,
) -> Vec<Value> {
    let mut codes = BTreeSet::new();
    let reports = child_rows.iter().map(|row| &row["report"]).chain([report]);
    for sealed in reports {
        for failure in sealed["failures"].as_array().into_iter().flatten() {
            codes.extend(failure["code"].as_str().filter(|code| is_code(code)));
        }
    }
    for gate in verdict["gates"].as_array().into_iter().flatten() {
        for blocker in gate["blockers"].as_array().into_iter().flatten() {
            codes.extend(blocker.as_str().filter(|code| is_code(code)));
        }
    }
    for study in studies {
        let leading = study["reason"]
            .as_str()
            .and_then(|reason| reason.split(':').next());
        codes.extend(leading.filter(|code| is_program_code(code)));
    }
    codes
        .into_iter()
        .map(|code| json!({ "code": code, "failure_code": plan_code(code) }))
        .collect()
}

pub(crate) fn is_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 80
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Shaped as the program spells its codes (`ProfileViolated`): a lone word such as a user or host name is not one.
fn is_program_code(token: &str) -> bool {
    is_code(token)
        && token.starts_with(|first: char| first.is_ascii_uppercase())
        && token.chars().skip(1).any(|c| c.is_ascii_uppercase())
        && token.chars().any(|c| c.is_ascii_lowercase())
}

/// Whether an exported `failure_codes` list is exactly codes with the names this program gives them.
pub(crate) fn codes_are_typed(value: &Value) -> bool {
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            row.as_object().is_some_and(|row| row.len() == 2)
                && row["code"].as_str().is_some_and(|code| {
                    is_code(code) && row["failure_code"] == json!(plan_code(code))
                })
        })
    })
}

/// A rebuilt report in the form the stored one was sealed in, so that an older sealed report still reconstructs.
pub(crate) fn as_sealed(mut rebuilt: ResearchReportV1, sealed_version: u32) -> ResearchReportV1 {
    if sealed_version == BEFORE_FAILURES {
        rebuilt.schema_version = BEFORE_FAILURES;
        rebuilt.failures.clear();
    }
    rebuilt
}

#[cfg(test)]
#[path = "report_failures_tests.rs"]
mod tests;
