//! Replay the live study judgement over independently rebuilt child records.
use std::{collections::BTreeMap, fs::File, os::fd::AsFd};

use super::{
    ResearchIntentV1, ResearchJournal,
    child_ledger::Disposition,
    child_study::{Stage, StudyResult},
    driver::{FailureClass, build_schedule},
    report::{AttemptEvidenceV1, ResearchReportV1, evidence_context_consistent},
    report_store::{read_evidence, read_private},
    study_executor::{AttemptsOutcome, judge},
};

/// Only qualified claims are accepted here. Other dispositions need their own independently
/// verifiable interruption or exclusion evidence, and are not promoted by this check.
pub(super) fn verify_qualification(
    dir: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    disposition: &Disposition,
    report: &serde_json::Value,
    raw_verified: bool,
    runtime_matched: bool,
) -> anyhow::Result<()> {
    let qualified = disposition.result == Some(StudyResult::Qualified);
    // A feature study that was not qualified is replayed too: its reason must follow from its sealed
    // records and its recorded per-attempt observation, never from a live boolean.
    let feature_unqualified = disposition.result == Some(StudyResult::Unqualified)
        && matches!(disposition.stage, Stage::Feature(_));
    // A justified abstention is replayed too: the study ran, the controller never applied the action, and its
    // own recorded abstention (with no receipts) must match the sealed attempt count.
    let abstained = disposition.result == Some(StudyResult::Unqualified)
        && matches!(disposition.stage, Stage::Action(_))
        && disposition.reason == "ActionNotIndicated";
    if !qualified && !feature_unqualified && !abstained {
        return Ok(());
    }
    let study = super::child_study::plan(parent)?
        .into_iter()
        .find(|study| study.study_sha256 == disposition.study_sha256)
        .ok_or_else(|| anyhow::anyhow!("qualified study is not planned"))?;
    let intent: ResearchIntentV1 = serde_json::from_slice(&read_private(dir, "intent.json", uid)?)?;
    let report: ResearchReportV1 = serde_json::from_value(report.clone())?;
    let journal = ResearchJournal::open(
        crate::syscall::openat_dir_nofollow(dir.as_fd(), "journal")?,
        uid,
        build_schedule(&intent)?,
    )?;
    let records = journal.verify()?;
    let terminal_failure = records
        .last()
        .and_then(|record| record.outcome.terminal_failure());
    let evidence_dir = File::from(crate::syscall::openat_dir_nofollow(
        dir.as_fd(),
        "evidence",
    )?);
    let evidence: BTreeMap<u32, AttemptEvidenceV1> = read_evidence(&evidence_dir, uid)?;
    let applied = read_private(dir, super::init_receipt::SETTINGS_RECEIPT, uid)
        .ok()
        .and_then(|bytes| super::init_receipt::read_settings_receipt(&bytes));
    // Every study this build verifies records what its profile left (an older one is not replayed).
    let conformance =
        super::settings_binding::conformances(&evidence, applied.as_deref(), &intent, &study, true);
    let (tail_metric, run_fps) = super::metric_plan::run_values(
        evidence
            .values()
            .filter_map(|item| item.native_completion.as_deref()),
    );
    let recorded = super::monitor_switch::judged_record(
        dir,
        uid,
        &study,
        &evidence,
        applied.as_deref().unwrap_or_default(),
        &intent,
    );
    let (activation, functional) = match recorded {
        Some((activation, functional, _)) => (activation, functional),
        None => feature_replay(dir, uid, &intent, &study, &evidence),
    };
    let outcome = AttemptsOutcome {
        planned_attempts: intent.max_attempts,
        source_order: intent.tools.iter().map(|tool| tool.source).collect(),
        attempts_used: u32::try_from(report.attempts_sealed)?,
        completed: u32::try_from(report.attempts_completed)?,
        failures: records
            .iter()
            .filter_map(|record| record.outcome.compatibility_failure().map(str::to_owned))
            .collect(),
        health_halt: terminal_failure == Some(FailureClass::Health),
        terminal_failure,
        context_consistent: evidence_context_consistent(&evidence, &intent),
        conformance,
        raw_verified,
        runtime_matched,
        tail_metric,
        run_fps,
        thermal_band: super::thermal::band(evidence.values().map(|item| item.thermal)),
        // The current historical receipts do not independently prove feature activation or an
        // action's objective and guardrails. Never promote those claims from a live boolean.
        comparison_valid: super::study_executor::comparison_valid(study.stage, &report.arms),
        action_metric_valid: matches!(study.stage, Stage::Action(_))
            && action_metric_valid(dir, uid, &intent, &evidence),
        action_not_indicated: matches!(study.stage, Stage::Action(action)
            if abstention_replay(dir, uid, u32::try_from(report.attempts_completed)?)
                && planner_observation_valid(dir, uid, action, &evidence)),
        stage_evidence: if study.stage == Stage::Init {
            let arms: Vec<&str> = parent
                .prefix_init_arms
                .iter()
                .map(|arm| arm.dir_name())
                .collect();
            read_private(dir, super::init_receipt::INIT_RECEIPT, uid)
                .ok()
                .and_then(|bytes| super::init_receipt::read_init_receipt(&bytes, &arms))
        } else if let Some(action) = study.stage.gated_action() {
            // Rebuilt from the sealed receipts and the schedule, the way the live run derived it from its gate. A pressure
            // control's own record is replayed beside this, by the study checks.
            Some(action_replay(
                dir, uid, parent.uid, action, &intent, &evidence,
            ))
        } else {
            // Activation reached the game and the kernel's witness proves the factor's modelled backend, or neither.
            match study.stage {
                Stage::Feature(_) if recorded.is_some() => recorded.map(|(_, _, proven)| proven),
                Stage::Feature(factor) => Some(
                    activation == Some(true)
                        && feature_proof_valid(dir, uid, factor, &intent, &evidence),
                ),
                // A case that was scored: the record on disk is the one its own archived windows give, and has a row.
                Stage::Diagnosis(case) => Some(
                    super::treatment::treatments_of(&intent)
                        .ok()
                        .flatten()
                        .is_some_and(|treatments| {
                            super::oracle_cases::diagnosis_campaign::replay(
                                dir,
                                uid,
                                case,
                                &super::child_verify_rules::processes_of(&evidence),
                                &treatments,
                            )
                            .is_ok_and(|record| record.row.is_some())
                        }),
                ),
                _ => None,
            }
        },
        activation,
        functional,
    };
    let replayed = judge(&study, &outcome);
    if qualified {
        anyhow::ensure!(
            replayed.result == StudyResult::Qualified && disposition.reason.is_empty(),
            "QualifiedStudyJudgementContradicted: {}",
            replayed.reason
        );
    } else {
        anyhow::ensure!(
            replayed.result == StudyResult::Unqualified && replayed.reason == disposition.reason,
            "UnqualifiedFeatureJudgementContradicted: {} vs {}",
            replayed.reason,
            disposition.reason
        );
    }
    Ok(())
}

/// A feature study's activation and function, rebuilt without the live run: the recorded per-attempt
/// observation must name exactly the completed slots with the treatments the intent's own schedule gives
/// them, and the game's report comes from the sealed native contexts. Anything missing or inconsistent is
/// `(None, None)`, which the judgement reads as unproven.
fn feature_replay(
    dir: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    study: &super::child_study::ChildStudy,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> (Option<bool>, Option<super::functional_probe::Functional>) {
    use super::Treatment;
    let Stage::Feature(factor) = study.stage else {
        return (None, None);
    };
    let replayed = (|| {
        let observed = super::init_receipt::read_feature_receipt(
            &read_private(dir, super::init_receipt::FEATURE_RECEIPT, uid).ok()?,
        )?;
        let schedule = super::treatment::treatments_of(intent).ok()??;
        // The same slots as the completed evidence, each with its scheduled treatment.
        if observed.keys().ne(evidence.keys())
            || observed
                .iter()
                .any(|(slot, (treatment, _))| schedule.get(*slot as usize) != Some(treatment))
        {
            return None;
        }
        let both = [Treatment::Off, Treatment::On]
            .iter()
            .all(|wanted| observed.values().any(|(t, _)| t == wanted));
        let activation = both && observed.values().all(|(_, reached)| *reached);
        let attempts: Vec<_> = evidence
            .iter()
            .map(|(slot, item)| {
                (
                    observed[slot].0,
                    item.native_completion
                        .as_deref()
                        .and_then(|native| native.context.as_ref()),
                )
            })
            .collect();
        Some((
            Some(activation),
            Some(super::functional_probe::probe(factor, &attempts)),
        ))
    })();
    replayed.unwrap_or((None, None))
}

/// Whether an action study's sealed receipts show an applied and restored action on every attempt the
/// schedule treated On, each attributed to the very process that attempt recorded. This is what the live gate
/// proved when it said the action had evidence; anything missing, malformed or unattributable is `false`.
/// Whether the receipt carries the controller's own `kept` or `reverted` end with a runnable-latency comparison that
/// the production objective reaches again from the recorded inputs: a keep only on an improvement, and a revert the
/// comparison would have kept was not the comparison's decision.
fn controller_reported_its_end(receipt: &serde_json::Value) -> bool {
    use crate::autotune::objective::{ObjectiveEvidence, ObjectiveKind};
    let Some(evidence) =
        serde_json::from_value::<ObjectiveEvidence>(receipt["controller_evidence"].clone())
            .ok()
            .filter(|evidence| {
                evidence.objective == ObjectiveKind::GameRunnableLatency && evidence.replays()
            })
    else {
        return false;
    };
    match receipt["controller_ended"].as_str() {
        Some("kept") => evidence.improved(),
        Some("reverted") => !evidence.improved(),
        _ => false,
    }
}

pub(super) fn action_replay(
    dir: &File,
    uid: u32,
    owner: u32,
    action: super::ResearchAction,
    intent: &ResearchIntentV1,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> bool {
    (|| -> Option<bool> {
        let receipts: serde_json::Value =
            serde_json::from_slice(&read_private(dir, "action-receipts.json", uid).ok()?).ok()?;
        super::child_verify_rules::receipts_valid(&receipts, action, owner).ok()?;
        // A qualifying action is one the controller itself reported ending, with the comparison it decided on; one that
        // only disappeared, or faulted, was not a measured decision.
        if !receipts.as_array()?.iter().all(controller_reported_its_end) {
            return Some(false);
        }
        let treatments = super::treatment::treatments_of(intent).ok()??;
        let processes = super::child_verify_rules::processes_of(evidence);
        // Every receipt's whole timeline lies inside the very attempt it is attributed to.
        for item in receipts.as_array()? {
            let process = processes.iter().find(|p| {
                item["pid"].as_u64() == Some(u64::from(p.pid.as_u32()))
                    && item["start_ticks"].as_u64() == Some(p.start_ticks)
            })?;
            let (permitted, settled) = (
                item["permitted_unix"].as_u64()?,
                item["settled_unix"].as_u64()?,
            );
            if permitted < process.started_unix || settled > process.completed_unix {
                return Some(false);
            }
        }
        let coverage =
            super::action_coverage::attribute(&receipts, &processes, &treatments).ok()?;
        if !coverage.applied_on_every_treated_attempt() {
            return Some(false);
        }
        // The gate's receipts are its own account; the controller's own journal must corroborate every one.
        let journal = read_provenance(dir, super::controller_provenance::FILE, uid)?;
        super::controller_provenance::verify(&journal, action, &receipts, &processes).ok()?;
        // And the privileged worker's own audit must show the apply and the restoration the receipts claim.
        let worker = read_provenance(dir, super::worker_provenance::FILE, uid)?;
        // A study that recorded where the export stood when it began must hold everything written from there.
        super::evidence_archive::cursor::replayed(
            read_provenance(dir, super::evidence_archive::cursor::START_FILE, uid).as_deref(),
            read_provenance(dir, super::evidence_archive::cursor::END_FILE, uid).as_deref(),
            &worker,
        )
        .ok()?;
        super::worker_provenance::verify(&worker, action, &intent.boot_id, &receipts, &processes)
            .ok()?;
        super::worker_provenance::bind_controller_tokens(&journal, &receipts, &worker).ok()?;
        Some(true)
    })()
    .unwrap_or(false)
}

/// One of the two archived accounts of a study's actions.
fn read_provenance(dir: &File, name: &str, uid: u32) -> Option<Vec<u8>> {
    let max = super::controller_provenance::MAX_BYTES;
    super::report_store::read_private_bounded(dir, name, uid, max).ok()
}

/// Whether the action study's own durable abstention record names exactly the completed attempts, says nothing
/// was applied, and sits beside no action receipts (an applied action would have left some).
/// Whether the kernel's witness of each attempt's game process proves the factor's modelled backend was in use on
/// every attempt treated On and on none treated Off. Live outcome and replay use this one function.
pub(super) fn feature_proof_valid(
    dir: &File,
    uid: u32,
    factor: super::ResearchFactor,
    intent: &ResearchIntentV1,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> bool {
    (|| {
        let bytes = read_private(dir, super::feature_proof::FILE, uid).ok()?;
        let treatments = super::treatment::treatments_of(intent).ok()??;
        let processes = super::child_verify_rules::processes_of(evidence);
        let [tool] = intent.tools.as_slice() else {
            return None;
        };
        super::feature_proof::verify(&bytes, tool.source, factor, &treatments, &processes).ok()
    })()
    .is_some()
}

/// Whether the planner's own sealed observation supports abstaining from this action over these completed attempts.
pub(super) fn planner_observation_valid(
    dir: &File,
    uid: u32,
    action: super::ResearchAction,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> bool {
    let processes = super::child_verify_rules::processes_of(evidence);
    // The observation must stand, and be exactly what the attempts' own raw windows counted.
    let slots: Vec<u32> = processes.iter().map(|process| process.slot).collect();
    let windows = super::resident_observer::archive::read_where_projected(
        dir,
        super::resident_observer::WINDOWS_FILE,
        uid,
        |row| {
            row["attempt"]
                .as_u64()
                .is_some_and(|a| slots.iter().any(|s| u64::from(*s) == a))
        },
        super::resident_observer::archive::without_epochs,
    )
    .ok();
    read_private(dir, super::planner_observation::FILE, uid).is_ok_and(|bytes| {
        super::planner_observation::verify(&bytes, action, &processes).is_ok()
            && windows.as_ref().is_some_and(|windows| {
                super::planner_observation::matches_windows(&bytes, action, windows, &processes)
                    .is_ok()
            })
    })
}

fn abstention_replay(dir: &File, uid: u32, completed: u32) -> bool {
    let recorded = read_private(dir, super::action_coverage::ABSTENTION_RECORD, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    recorded.is_some_and(|value| {
        value["completed"].as_u64() == Some(u64::from(completed)) && value["applied"] == 0
    }) && matches!(
        crate::syscall::openat_nofollow(dir.as_fd(), "action-receipts.json"),
        Err(ref error) if error.kind() == std::io::ErrorKind::NotFound
    )
}

/// Whether the action study's sealed paired-latency record is a valid measurement for this schedule and these
/// attempts. Live outcome and replay both use this one function; absent or unreadable is simply not valid.
pub(super) fn action_metric_valid(
    dir: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> bool {
    action_result(dir, uid, intent, evidence).is_some()
}

/// The study's runnable-latency result, reconstructed from its sealed paired record, or `None` when it is not a valid
/// measurement of these attempts.
pub(super) fn action_result(
    dir: &File,
    uid: u32,
    intent: &ResearchIntentV1,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
) -> Option<super::action_latency::LatencyResult> {
    let bytes = read_private(dir, super::action_latency::FILE, uid).ok()?;
    let treatments = super::treatment::treatments_of(intent).ok()??;
    let processes = super::child_verify_rules::processes_of(evidence);
    let result = super::action_latency::verify(&bytes, &treatments, &processes).ok()?;
    // The sealed windows must be exactly what the attempts' own epochs and the gate's receipts give.
    let read = |name: &str| -> Option<serde_json::Value> {
        serde_json::from_slice(&read_private(dir, name, uid).ok()?).ok()
    };
    let (record, receipts) = (
        serde_json::from_slice::<serde_json::Value>(&bytes).ok()?,
        read("action-receipts.json")?,
    );
    // Each process's own raw window, read alone and exactly one of it: the replay never holds every window's epochs at once.
    let window_of = |process: &super::child_verify::AttemptProcess| {
        sole_row_of(dir, uid, super::resident_observer::WINDOWS_FILE, process)
    };
    super::action_epochs::record_matches_epochs(&record, &window_of, &receipts, &processes).ok()?;
    // And the guard facts are what its archived raw events give over those same stretches.
    let entry_of = |process: &super::child_verify::AttemptProcess| {
        sole_row_of(
            dir,
            uid,
            super::resident_observer::guard_events::FILE,
            process,
        )
    };
    super::resident_observer::guard_events::record_matches_events(
        &record, &entry_of, &receipts, &processes,
    )
    .ok()?;
    Some(result)
}

/// The result an action child's report carries into the bundle, read from the child's own directory.
pub(super) fn action_result_of_child(dir: &File, uid: u32) -> Option<serde_json::Value> {
    let intent: ResearchIntentV1 =
        serde_json::from_slice(&read_private(dir, "intent.json", uid).ok()?).ok()?;
    let evidence_dir =
        File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), "evidence").ok()?);
    let evidence = read_evidence(&evidence_dir, uid).ok()?;
    action_result(dir, uid, &intent, &evidence).map(|result| result.to_json())
}

/// The one row of the archive `file` that belongs to exactly this attempt process (its attempt, pid and start time),
/// read alone. None when there is no such row or more than one: a duplicate would let the first hide the second.
fn sole_row_of(
    dir: &File,
    uid: u32,
    file: &str,
    process: &super::child_verify::AttemptProcess,
) -> Option<serde_json::Value> {
    let rows = super::resident_observer::archive::read_where(dir, file, uid, |row| {
        row["attempt"].as_u64() == Some(u64::from(process.slot))
            && row["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
            && row["start_ticks"].as_u64() == Some(process.start_ticks)
    })
    .ok()?;
    let [row] = rows.as_array()?.as_slice() else {
        return None;
    };
    Some(row.clone())
}
