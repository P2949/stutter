//! The diagnosis cases as a campaign keeps them: the truth file written once before any case's study begins, each
//! study's case record derived from its own archived window and raw events, and the capture written once every planned
//! case has a record. Sealing and verification derive the row by the same function, from the same archived files.

use std::{fs::File, os::fd::AsFd};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Capture, DiagnosisRow, TruthCommitment, TruthRow,
    diagnosis_case::{CaseSetup, CaseWindow, DiagnosisCase, row},
    truths_digest,
};
use crate::autotune::research::{
    ResearchIntentV1, Treatment,
    child_study::{self, Stage},
    child_verify::AttemptProcess,
    report_store::{read_private, write_new},
    resident_observer::{
        WINDOWS_FILE, archive,
        guard_events::{self, GuardEvent},
    },
};

/// A study's case record.
pub const CASE_FILE: &str = "diagnosis-case.json";
const TRUTH_FILE: &str = "oracle-truth-campaign.json";
const CAPTURE_FILE: &str = "oracle-capture-campaign.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseRecord {
    pub case: DiagnosisCase,
    pub setup: CaseSetup,
    pub row: Option<DiagnosisRow>,
    /// Why the attempt did not have the case's condition.
    pub refused: Option<String>,
}

/// The planned cases of a campaign, with their study directory names.
fn planned(intent: &ResearchIntentV1) -> anyhow::Result<Vec<(DiagnosisCase, String)>> {
    Ok(child_study::plan(intent)?
        .into_iter()
        .filter_map(|study| match study.stage {
            Stage::Diagnosis(case) => Some((case, study.study_sha256[..16].to_owned())),
            _ => None,
        })
        .collect())
}

fn already(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists)
}

/// Freeze the truths of every planned case, once. A commitment already there is left as it is; the capture binds to its
/// bytes.
pub fn commit_truths(campaign: &File, intent: &ResearchIntentV1, now: u64) -> anyhow::Result<()> {
    let truths: Vec<TruthRow> = planned(intent)?
        .iter()
        .map(|(case, _)| case.truth_row())
        .collect();
    let commitment = TruthCommitment {
        schema: 2,
        intent_sha256: intent.digest()?,
        committed_unix: now,
        truths_sha256: truths_digest(&truths),
        truths,
    };
    match write_new(
        campaign,
        TRUTH_FILE,
        &serde_json::to_vec_pretty(&commitment)?,
    ) {
        Err(error) if !already(&error) => Err(error),
        _ => Ok(()),
    }
}

/// The row the study's archived window and raw events give for `case`, for the attempt `process` ran.
pub fn derive(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    setup: &CaseSetup,
    process: &AttemptProcess,
) -> Result<DiagnosisRow, &'static str> {
    const UNOBSERVED: &str = "DiagnosisAttemptUnobserved";
    let of_attempt = |entry: &Value| {
        entry["attempt"].as_u64() == Some(u64::from(process.slot))
            && entry["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
            && entry["start_ticks"].as_u64() == Some(process.start_ticks)
    };
    let find = |name: &str| -> Result<Value, &'static str> {
        archive::read_array(study, name, uid)
            .map_err(|_| UNOBSERVED)?
            .as_array()
            .and_then(|entries| entries.iter().find(|entry| of_attempt(entry)).cloned())
            .ok_or(UNOBSERVED)
    };
    let window = find(WINDOWS_FILE)?;
    let events = find(guard_events::FILE)?;
    let count = |name: &str| window[name].as_u64().ok_or(UNOBSERVED);
    let truncated = events["truncated"] != false;
    let events: Vec<GuardEvent> =
        serde_json::from_value(events["events"].clone()).map_err(|_| UNOBSERVED)?;
    let unclean = count("lost_events")?
        .saturating_add(count("invalid_intervals")?)
        .saturating_add(u64::from(window["target_changed"] != false));
    row(
        case,
        setup,
        &CaseWindow {
            events: &events,
            started_unix: count("started_unix")?,
            ended_unix: count("ended_unix")?,
            lost_events: unclean,
            truncated,
            evaluations: count("evaluations")?,
            candidates: count("affinity_candidates")?.saturating_add(count("cgroup_candidates")?),
        },
    )
}

/// Write a study's case record from what the campaign did (`setup`) and what was archived; `true` when it has a row.
pub fn seal(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    setup: CaseSetup,
    process: &AttemptProcess,
) -> anyhow::Result<bool> {
    let derived = derive(study, uid, case, &setup, process);
    let record = CaseRecord {
        case,
        setup,
        refused: derived.as_ref().err().map(|why| (*why).to_owned()),
        row: derived.ok(),
    };
    match write_new(study, CASE_FILE, &serde_json::to_vec_pretty(&record)?) {
        Err(error) if !already(&error) => return Err(error),
        _ => {}
    }
    Ok(record.row.is_some())
}

/// The recorded row of a study is the one its own archived files give.
pub fn replay(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    processes: &[AttemptProcess],
    treatments: &[Treatment],
) -> Result<(), &'static str> {
    const WHY: &str = "DiagnosisRowNotFromTheStudy";
    let record: CaseRecord = read_private(study, CASE_FILE, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(WHY)?;
    let process = processes
        .iter()
        .find(|process| process.slot == record.setup.attempt)
        .filter(|process| treatments.get(process.slot as usize) == Some(&Treatment::On))
        .ok_or(WHY)?;
    if record.case != case || record.row != Some(derive(study, uid, case, &record.setup, process)?)
    {
        return Err(WHY);
    }
    Ok(())
}

/// Once every planned case has a record, write the capture bound to the committed truths. A case without a row is left
/// out, so the oracle refuses a set that is not complete.
pub fn capture_when_complete(
    campaign: &File,
    studies: &File,
    intent: &ResearchIntentV1,
    now: u64,
) -> anyhow::Result<bool> {
    let mut diagnoses = Vec::new();
    for (_, name) in planned(intent)? {
        let Ok(dir) = crate::syscall::openat_dir_nofollow(studies.as_fd(), &name).map(File::from)
        else {
            return Ok(false);
        };
        let Ok(bytes) = read_private(&dir, CASE_FILE, intent.uid) else {
            return Ok(false);
        };
        diagnoses.extend(serde_json::from_slice::<CaseRecord>(&bytes)?.row);
    }
    let commitment = read_private(campaign, TRUTH_FILE, intent.uid)?;
    let capture = Capture {
        schema: 2,
        intent_sha256: intent.digest()?,
        captured_unix: now,
        truth_commitment_sha256: stutter_core::hash::sha256_hex(&commitment),
        diagnoses,
    };
    match write_new(
        campaign,
        CAPTURE_FILE,
        &serde_json::to_vec_pretty(&capture)?,
    ) {
        Err(error) if !already(&error) => Err(error),
        _ => Ok(true),
    }
}
