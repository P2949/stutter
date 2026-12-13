//! The diagnosis cases as a campaign keeps them: the truth file written once before any case's study begins, each
//! study's case record derived from its own archived window and raw events, and the capture written once every planned
//! case has a record. Sealing and verification derive the row by the same function, from the same archived files.

use std::{fs::File, os::fd::AsFd};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Capture, CaseFile, DiagnosisRow, Evaluation, TruthCommitment, TruthRow,
    diagnosis_case::{CaseSetup, CaseWindow, DiagnosisCase, Measured, row},
    evaluate, truths_digest,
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
    /// Why the attempts did not show the case's condition.
    pub refused: Option<String>,
    /// The untreated attempt the treated one was matched with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub untreated: Option<u32>,
    /// What the untreated and treated attempts measured, from their own windows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured: Option<[Measured; 2]>,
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

const UNOBSERVED: &str = "DiagnosisAttemptUnobserved";

/// One attempt's archived window and raw events.
struct Archived {
    window: Value,
    events: Vec<GuardEvent>,
    truncated: bool,
    histogram: Vec<crate::metrics::LatencyHistogramBucket>,
}

impl Archived {
    fn read(study: &File, uid: u32, process: &AttemptProcess) -> Result<Self, &'static str> {
        let of_attempt = |entry: &Value| {
            entry["attempt"].as_u64() == Some(u64::from(process.slot))
                && entry["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && entry["start_ticks"].as_u64() == Some(process.start_ticks)
        };
        let find = |name: &str| -> Result<Value, &'static str> {
            // This attempt's entry, kept alone; the archive is walked one entry at a time. A second entry for the same
            // attempt is a conflict, never ignored in favor of the first.
            let mut found: Option<Value> = None;
            let mut duplicate = false;
            archive::for_each_chunk(study, name, uid, archive::MAX_ARCHIVE_BYTES, |_, entry| {
                if of_attempt(&entry) {
                    duplicate |= found.is_some();
                    found.get_or_insert(entry);
                }
                Ok(())
            })
            .map_err(|_| UNOBSERVED)?;
            if duplicate {
                return Err(UNOBSERVED);
            }
            found.ok_or(UNOBSERVED)
        };
        let window = find(WINDOWS_FILE)?;
        let events = find(guard_events::FILE)?;
        Ok(Self {
            truncated: events["truncated"] != false,
            events: guard_events::decode_events(&events).ok_or(UNOBSERVED)?,
            histogram: serde_json::from_value(window["histogram"].clone())
                .map_err(|_| UNOBSERVED)?,
            window,
        })
    }

    fn view(&self) -> Result<CaseWindow<'_>, &'static str> {
        let count = |name: &str| self.window[name].as_u64().ok_or(UNOBSERVED);
        Ok(CaseWindow {
            events: &self.events,
            histogram: &self.histogram,
            max_ns: count("max_ns")?,
            started_unix: count("started_unix")?,
            ended_unix: count("ended_unix")?,
            lost_events: count("lost_events")?
                .saturating_add(count("invalid_intervals")?)
                .saturating_add(u64::from(self.window["target_changed"] != false)),
            truncated: self.truncated,
            evaluations: count("evaluations")?,
            candidates: count("affinity_candidates")?.saturating_add(count("cgroup_candidates")?),
        })
    }
}

/// What the two attempts of a case study measured and the row they give for `case`.
pub struct Derived {
    pub row: Result<DiagnosisRow, &'static str>,
    pub measured: Option<[Measured; 2]>,
}

/// Derive from the study's archived windows and raw events of the untreated and treated attempts.
pub fn derive(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    setup: &CaseSetup,
    (untreated, treated): (&AttemptProcess, &AttemptProcess),
) -> Derived {
    let none = |why| Derived {
        row: Err(why),
        measured: None,
    };
    let (off, on) = match (
        Archived::read(study, uid, untreated),
        Archived::read(study, uid, treated),
    ) {
        (Ok(off), Ok(on)) => (off, on),
        (Err(why), _) | (_, Err(why)) => return none(why),
    };
    match (off.view(), on.view()) {
        (Ok(off), Ok(on)) => Derived {
            row: row(case, setup, &off, &on).map(|mut row| {
                row.target = format!(
                    "pid={} start_ticks={}",
                    treated.pid.as_u32(),
                    treated.start_ticks
                );
                row.actions = action_account(study, uid, treated);
                row
            }),
            measured: Some([Measured::of(&off), Measured::of(&on)]),
        },
        (Err(why), _) | (_, Err(why)) => none(why),
    }
}

/// What the attempt's receipts say was applied to its process and restored: `none` for a study without receipts, as a
/// diagnosis study applies nothing, and `unreadable` where a receipt file is there but cannot be read.
fn action_account(study: &File, uid: u32, process: &AttemptProcess) -> String {
    const RECEIPTS: &str = "action-receipts.json";
    if crate::syscall::openat_nofollow(study.as_fd(), RECEIPTS)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
    {
        return "none".to_owned();
    }
    let Some(receipts) = read_private(study, RECEIPTS, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
    else {
        return "unreadable".to_owned();
    };
    let lines: Vec<String> = receipts
        .iter()
        .filter(|receipt| {
            receipt["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && receipt["start_ticks"].as_u64() == Some(process.start_ticks)
        })
        .map(|receipt| {
            format!(
                "{} from {} to {} restored {}",
                receipt["action"], receipt["original"], receipt["applied"], receipt["restored"]
            )
            .chars()
            .take(320)
            .collect()
        })
        .take(8)
        .collect();
    if lines.is_empty() {
        "none".to_owned()
    } else {
        lines.join("; ")
    }
}

/// Write a study's case record from what the campaign did (`setup`) and what was archived; `true` when it has a row.
pub fn seal(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    setup: CaseSetup,
    attempts: (&AttemptProcess, &AttemptProcess),
) -> anyhow::Result<bool> {
    let derived = derive(study, uid, case, &setup, attempts);
    let record = CaseRecord {
        case,
        // The host's own refusal is the reason, where there is one.
        refused: setup
            .blocked
            .clone()
            .or_else(|| derived.row.as_ref().err().map(|why| (*why).to_owned())),
        setup,
        row: derived.row.ok(),
        untreated: Some(attempts.0.slot),
        measured: derived.measured,
    };
    match write_new(study, CASE_FILE, &serde_json::to_vec_pretty(&record)?) {
        Err(error) if !already(&error) => return Err(error),
        _ => {}
    }
    Ok(record.row.is_some())
}

/// The recorded row, measurements and refusal of a study are the ones its own archived files give, for the treated and
/// untreated attempts of its schedule.
pub fn replay(
    study: &File,
    uid: u32,
    case: DiagnosisCase,
    processes: &[AttemptProcess],
    treatments: &[Treatment],
) -> Result<CaseRecord, &'static str> {
    const WHY: &str = "DiagnosisRowNotFromTheStudy";
    let record: CaseRecord = read_private(study, CASE_FILE, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(WHY)?;
    let side = |slot: u32, treatment: Treatment| {
        processes
            .iter()
            .find(|process| process.slot == slot)
            .filter(|process| treatments.get(process.slot as usize) == Some(&treatment))
            .ok_or(WHY)
    };
    let treated = side(record.setup.attempt, Treatment::On)?;
    let untreated = side(record.untreated.ok_or(WHY)?, Treatment::Off)?;
    let derived = derive(study, uid, case, &record.setup, (untreated, treated));
    let refused = record
        .setup
        .blocked
        .clone()
        .or_else(|| derived.row.as_ref().err().map(|why| (*why).to_owned()));
    if record.case != case
        || record.row != derived.row.ok()
        || record.measured != derived.measured
        || record.refused != refused
    {
        return Err(WHY);
    }
    Ok(record)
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

/// The campaign's oracle evaluation, rebuilt from each planned case study's own files: the one truth commitment must say
/// exactly the planned cases' truths, and every planned case must give a record that replays from its study's archived
/// attempts. A case the host itself ruled out is left out of both sides; nothing else may be missing.
pub fn evaluate_reconstructed(
    campaign: &File,
    parent: &ResearchIntentV1,
) -> Result<Evaluation, &'static str> {
    let uid = parent.uid;
    let digest = parent.digest().map_err(|_| "OracleCasesInvalid")?;
    let commitment: TruthCommitment = read_private(campaign, TRUTH_FILE, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("NoOracleCases")?;
    let cases = planned(parent).map_err(|_| "OracleCasesInvalid")?;
    let truths: Vec<TruthRow> = cases.iter().map(|(case, _)| case.truth_row()).collect();
    if cases.is_empty() {
        return Err("NoOracleCases");
    }
    if commitment.schema != 2
        || commitment.intent_sha256 != digest
        || commitment.truths_sha256 != truths_digest(&truths)
        || commitment.truths != truths
    {
        return Err("OracleTruthsNotTheCommittedOnes");
    }
    let studies = crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies")
        .map(File::from)
        .map_err(|_| "OracleCaseNotReconstructed")?;
    let (mut scored, mut rows) = (Vec::new(), Vec::new());
    for ((case, name), truth) in cases.iter().zip(truths) {
        let record = reconstructed(&studies, name, uid, *case)?;
        // Only the host's own ruling out of the separated control, which its raw topology bears out, leaves a case out;
        // any other exclusion is a failure, not a missing row.
        if record.setup.blocked.is_some() {
            if *case == DiagnosisCase::Separated
                && record.setup.blocked.as_deref() == Some("BlockedNoSeparateCores")
                && record.setup.leaves_no_separate_core()
            {
                continue;
            }
            return Err("OracleCaseExclusionUnsupported");
        }
        rows.push(record.row.ok_or("OracleCaseConditionNotShown")?);
        scored.push(truth);
    }
    evaluate(&CaseFile {
        schema: 1,
        committed_unix: commitment.committed_unix,
        truths_sha256: truths_digest(&scored),
        truths: scored,
        diagnoses: rows,
    })
}

fn reconstructed(
    studies: &File,
    name: &str,
    uid: u32,
    case: DiagnosisCase,
) -> Result<CaseRecord, &'static str> {
    const WHY: &str = "OracleCaseNotReconstructed";
    let study = crate::syscall::openat_dir_nofollow(studies.as_fd(), name)
        .map(File::from)
        .map_err(|_| WHY)?;
    let child: ResearchIntentV1 = read_private(&study, "intent.json", uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or(WHY)?;
    let treatments = crate::autotune::research::treatment::treatments_of(&child)
        .ok()
        .flatten()
        .ok_or(WHY)?;
    let evidence = crate::syscall::openat_dir_nofollow(study.as_fd(), "evidence")
        .map(File::from)
        .map_err(|_| WHY)?;
    let processes = crate::autotune::research::report_store::read_evidence(&evidence, uid)
        .map(|items| crate::autotune::research::child_verify_rules::processes_of(&items))
        .map_err(|_| WHY)?;
    replay(&study, uid, case, &processes, &treatments).map_err(|_| WHY)
}
