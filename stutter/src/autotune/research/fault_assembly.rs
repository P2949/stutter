//! The fault matrix assembled by the campaign itself from verified records, with nothing for anyone to put together by
//! hand: the benign classes from the campaign's own probe records beside its studies, the destructive ones from fixture
//! evidence already beside the study root. A receipt is written only when it would attest; otherwise a note says which
//! classes have no passing record, and nothing is called a matrix.

use std::{
    fs::File,
    os::{fd::AsFd, unix::fs::MetadataExt},
    path::Path,
};

use serde_json::{Value, json};

use super::{
    DESTRUCTIVE_CLASSES, EVIDENCE_DIR, FaultCase, Mode, Outcome, REQUIRED_CLASSES, fault_fixtures,
    semantics,
};
use crate::autotune::research::report_store::write_new;

const PROBE_PREFIX: &str = "fault-probe-";
const NOTE_PREFIX: &str = "fault-assembly-";
/// Where each frozen obligation's single terminal outcome is kept, in the campaign directory.
pub(crate) const OUTCOMES_FILE: &str = "fault-obligation-outcomes.json";
pub(crate) const MAX_RECORD: u64 = super::super::controller_provenance::MAX_BYTES.saturating_mul(2);

fn probe_file(class: &str) -> Option<&'static str> {
    Some(match class {
        "wrong_target_refused" => "fault-probe-wrong-target.json",
        "single_use_ticket_replay_refused" => "fault-probe-ticket-replay.json",
        "launch_cancellation_bounded" => "fault-probe-launch-cancellation.json",
        "unresolved_launch_retains_ownership" => "fault-probe-unresolved-ownership.json",
        "other_process_intact_after_action" => "fault-probe-other-intact.json",
        "focus_interruption_cancels_and_restores" => "fault-probe-focus-interruption.json",
        "worker_denial_restores_without_write" => "fault-probe-worker-denial.json",
        _ => return None,
    })
}

fn record_at(path: &Path) -> Option<(Vec<u8>, Value, u64)> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_RECORD {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let record = serde_json::from_slice(&bytes).ok()?;
    Some((bytes, record, u64::try_from(meta.mtime()).ok()?))
}

fn files_in(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    files.sort();
    files
}

const LAUNCH_BOUND: [&str; 4] = [
    "launch_cancellation_bounded",
    "focus_interruption_cancels_and_restores",
    "unresolved_launch_retains_ownership",
    "worker_denial_restores_without_write",
];

pub(super) fn is_launch_bound(class: &str) -> bool {
    LAUNCH_BOUND.contains(&class)
}

/// A cancellation or unresolved-launch record is tied back to the private intent, immutable schedule, and durable launch
/// request that actually exist in its study directory. Its fields alone are not accepted as their own provenance.
fn launch_binding_matches(path: &Path, class: &str, detail: &Value) -> bool {
    path.parent()
        .is_some_and(|study| launch_binding_in(study, class, detail))
}

/// The same join from the study directory itself, so the final verification can repeat it from the evidence it reads back rather
/// than trust that assembly did.
pub(super) fn launch_binding_in(study_path: &Path, class: &str, detail: &Value) -> bool {
    if !is_launch_bound(class) {
        return true;
    }
    let Ok(study) = crate::syscall::open_dir_no_symlinks(study_path) else {
        return false;
    };
    let study = File::from(study);
    let uid = crate::syscall::geteuid();
    let Ok(intent_bytes) =
        crate::autotune::research::report_store::read_private(&study, "intent.json", uid)
    else {
        return false;
    };
    let Ok(intent) =
        serde_json::from_slice::<crate::autotune::research::ResearchIntentV1>(&intent_bytes)
    else {
        return false;
    };
    let Some(funnel_study_sha256) = intent.child_study_sha256.as_deref() else {
        return false;
    };
    let Ok(schedule) = crate::autotune::research::driver::build_schedule(&intent) else {
        return false;
    };
    let Ok(intent_sha256) = intent.digest() else {
        return false;
    };
    // A planned study's directory is named by its digest; a dedicated slot's launch tree by its case, under the slots' directory
    // (whose intent `attempt_ref` requires to be the slot's own derivation).
    let named = |name: &str| {
        funnel_study_sha256.starts_with(name)
            || (name == super::dedicated_slots::proof::launch_dir_name(class)
                && study_path
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|dir| dir == super::dedicated_slots::DIR))
    };
    if study_path
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| !named(name))
    {
        return false;
    }
    let planned = &detail["planned"];
    let Some(index) = planned["slot_index"]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
    else {
        return false;
    };
    let Some(attempt) = planned["try"].as_u64().and_then(|n| u8::try_from(n).ok()) else {
        return false;
    };
    let Some(mut slot) = schedule.get(index).cloned() else {
        return false;
    };
    slot.attempt = attempt;
    let Some(tool) = intent.tools.iter().find(|tool| tool.source == slot.arm) else {
        return false;
    };
    let expected_arm = serde_json::to_value(slot.arm)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned));
    if planned["case_id"] != class
        || planned["study_sha256"] != intent_sha256
        || planned["funnel_study_sha256"] != funnel_study_sha256
        || planned["context_sha256"] != slot.context_sha256
        || planned["arm"].as_str() != expected_arm.as_deref()
        || planned["build_id"].as_u64() != Some(intent.build_id)
        || planned["tool_identity_sha256"] != tool.identity_sha256
        || planned["boot_id"] != intent.boot_id
        || planned["source_sha256"] != intent.source_sha256
        || planned["policy_sha256"] != intent.policy_sha256
        || planned["intent_sha256"] != stutter_core::hash::sha256_hex(&intent_bytes)
    {
        return false;
    }
    let Ok(dispatch) = crate::syscall::openat_dir_nofollow(study.as_fd(), "dispatch") else {
        return false;
    };
    let Ok(attempt_dir) = crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &slot.dir_name())
    else {
        return false;
    };
    let attempt_dir = File::from(attempt_dir);
    let Ok(request) = crate::autotune::research::report_store::read_private(
        &attempt_dir,
        "launch-requested",
        uid,
    ) else {
        return false;
    };
    if detail["launch_request_sha256"] != stutter_core::hash::sha256_hex(&request) {
        return false;
    }
    if class == "unresolved_launch_retains_ownership" {
        let Ok(journal) = crate::syscall::openat_dir_nofollow(study.as_fd(), "journal") else {
            return false;
        };
        let journal = File::from(journal);
        let Ok((recovered, active)) = crate::autotune::research::ResearchJournal::open_for_recovery(
            journal.into(),
            uid,
            schedule,
        ) else {
            return false;
        };
        // The journal boundary the refusal was observed at: how many tries were sealed while this one was the open, owned try.
        let Some(before) = detail["journal_sealed_before"]
            .as_u64()
            .and_then(|count| usize::try_from(count).ok())
        else {
            return false;
        };
        let (Ok(count), Ok(sealed)) = (
            recovered.sealed_try_count(),
            recovered
                .sealed_try_records()
                .or_else(|_| Ok::<_, anyhow::Error>(Vec::new())),
        ) else {
            return false;
        };
        // Either the exact try is still the one unsealed attempt at that same boundary (the record was read before settlement), or
        // its later independent settlement is the one seal added since: the refusal happened while that try was unresolved and
        // owned, and nothing else was sealed in between. A different unsealed attempt, a moved boundary, or a try that was never
        // sealed proves nothing.
        return match active {
            Some(recorded) => recorded == slot && count == before,
            None => {
                count == before.saturating_add(1) && sealed.iter().any(|record| record.slot == slot)
            }
        };
    }
    let Ok(journal) = crate::syscall::openat_dir_nofollow(study.as_fd(), "journal") else {
        return false;
    };
    let Ok(journal) =
        crate::autotune::research::ResearchJournal::open(File::from(journal).into(), uid, schedule)
    else {
        return false;
    };
    // The journal's own outcome for that exact try must be the one the fault is: a cancelled attempt, a desktop interruption, a
    // completed attempt the worker refused a request in. A try that only exists, or ended some other way, proves nothing.
    use crate::autotune::research::AttemptOutcome;
    journal.sealed_try_records().is_ok_and(|records| {
        records.into_iter().any(|record| {
            record.slot == slot
                && match (&record.outcome, class) {
                    (AttemptOutcome::Failed { code }, "launch_cancellation_bounded") => {
                        code == "Cancelled"
                    }
                    (
                        AttemptOutcome::ClassifiedFailure { code, .. },
                        "focus_interruption_cancels_and_restores",
                    ) => code == "DesktopInterrupted",
                    (AttemptOutcome::Completed { .. }, "worker_denial_restores_without_write") => {
                        true
                    }
                    _ => false,
                }
        })
    })
}

/// The record with the worker's own history, archived beside it, carried inside it: what the final verifier reads to judge the
/// bystander is then part of the evidence it hashes, and is the worker's account, not the record's. A record with no history
/// beside it is returned unchanged and cannot stand.
fn with_worker_history(class: &str, mut record: Value, dir: Option<&Path>) -> Value {
    if ![
        "other_process_intact_after_action",
        "focus_interruption_cancels_and_restores",
        "worker_denial_restores_without_write",
    ]
    .contains(&class)
    {
        return record;
    }
    // Whatever history the probe wrote about itself is not the worker's account.
    if let Some(detail) = record["detail"].as_object_mut() {
        detail.remove("worker_history");
    }
    let history = dir
        .and_then(|dir| {
            std::fs::read(dir.join(crate::autotune::research::worker_provenance::FILE)).ok()
        })
        .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok());
    // Only an intact, gapless and lossless stretch of the worker's chain is carried, each entry with the transaction,
    // success, order, boot and action it names; anything else leaves the record with no history, and it cannot stand.
    if let Some(history) = history
        && crate::autotune::research::worker_provenance::intact(&history).is_ok()
    {
        let compact: Vec<Value> = history
            .iter()
            .map(|entry| {
                json!({ "event": entry["event"], "pid": entry["process"]["pid"],
                    "start_ticks": entry["process"]["start_ticks"], "transaction": entry["transaction"],
                    "success": entry["success"], "seq": entry["seq"], "boot_id": entry["boot_id"],
                    "action_id": entry["action_id"], "request": entry["request"],
                    "response": entry["response"], "request_sha256": entry["request_sha256"],
                    "response_sha256": entry["response_sha256"], "refusal_code": entry["refusal_code"] })
            })
            .collect();
        record["detail"]["worker_history"] = Value::Array(compact);
    }
    record
}

/// The attempt a benign record was observed in, only when the study it sits in is one of this campaign's own: its intent is a derivation
/// of the campaign's frozen intent (same user, boot, session, build, source, policy and window), and its study is one the campaign's
/// plan names. A record from any other campaign's tree, or one whose `planned` names another study, has none.
pub(super) fn attempt_ref(
    path: &Path,
    detail: &Value,
    parent: &crate::autotune::research::ResearchIntentV1,
) -> Option<super::AttemptRef> {
    let study_path = path.parent()?;
    let study = File::from(crate::syscall::open_dir_no_symlinks(study_path).ok()?);
    let child: crate::autotune::research::ResearchIntentV1 = serde_json::from_slice(
        &crate::autotune::research::report_store::read_private(
            &study,
            "intent.json",
            crate::syscall::geteuid(),
        )
        .ok()?,
    )
    .ok()?;
    let funnel = child.child_study_sha256.clone()?;
    // A reserved dedicated slot's launch tree is this campaign's only when its intent is exactly the slot's derivation.
    let dedicated = study_path
        .parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir == super::dedicated_slots::DIR)
        && study_path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".launch"))
            .and_then(|case| super::dedicated_slots::proof::slot_study(parent, case))
            .is_some_and(|slot| slot == child);
    let ours = dedicated
        || parent.child_study_sha256.is_none()
            && child.uid == parent.uid
            && child.boot_id == parent.boot_id
            && child.session_id == parent.session_id
            && child.app_id == parent.app_id
            && child.build_id == parent.build_id
            && child.source_sha256 == parent.source_sha256
            && child.policy_sha256 == parent.policy_sha256
            && child.game_executable_sha256 == parent.game_executable_sha256
            && child.launcher_executable_sha256 == parent.launcher_executable_sha256
            && child.game_content_sha256 == parent.game_content_sha256
            && child.issued_unix_seconds == parent.issued_unix_seconds
            && child.deadline_unix_seconds == parent.deadline_unix_seconds
            && study_path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| funnel.starts_with(name))
            && crate::autotune::research::child_study::plan(parent)
                .ok()?
                .iter()
                .any(|planned| planned.study_sha256 == funnel);
    let planned = &detail["planned"];
    if !ours || (planned.is_object() && planned["funnel_study_sha256"] != funnel.as_str()) {
        return None;
    }
    Some(super::AttemptRef {
        funnel_study_sha256: funnel,
        slot_index: planned["slot_index"].as_u64(),
        attempt: planned["try"].as_u64(),
        launch_request_sha256: detail["launch_request_sha256"].as_str().map(str::to_owned),
    })
}

/// A passing record for `class`, only if the available history for that class is consistent. A later or
/// contradictory failure cannot be hidden by finding an earlier pass first.
fn passing(
    files: &[std::path::PathBuf],
    class: &str,
    binary: &str,
    parent: Option<&crate::autotune::research::ResearchIntentV1>,
) -> Option<(Vec<u8>, FaultCase)> {
    let (mode, name) = if DESTRUCTIVE_CLASSES.contains(&class) {
        (Mode::Fixture, "fixture")
    } else {
        (Mode::Physical, "physical")
    };
    let mut latest = None;
    for path in files {
        let is_expected_file = probe_file(class).is_some_and(|expected| {
            path.file_name().and_then(|name| name.to_str()) == Some(expected)
        });
        let Some((mut bytes, record, observed_unix)) = record_at(path) else {
            if is_expected_file {
                return None;
            }
            continue;
        };
        if record["class"] != class {
            if is_expected_file {
                return None;
            }
            continue;
        }
        let record = with_worker_history(class, record, path.parent());
        let attempt = match (mode, parent) {
            (Mode::Physical, Some(parent)) => attempt_ref(path, &record["detail"], parent),
            _ => None,
        };
        let stands = record["class"] == class
            && record["mode"] == name
            && record["outcome"] == "passed"
            && record["binary_sha256"] == binary
            && (mode == Mode::Fixture
                || (attempt.is_some()
                    && semantics::reconstructed(class, &record).is_ok()
                    && launch_binding_matches(path, class, &record["detail"])));
        if mode == Mode::Physical {
            bytes = serde_json::to_vec_pretty(&record).ok()?;
        }
        if !stands {
            return None;
        }
        let case = FaultCase {
            class: class.to_owned(),
            mode,
            outcome: Outcome::Passed,
            evidence_sha256: stutter_core::hash::sha256_hex(&bytes),
            observed_unix,
            attempt,
        };
        if latest
            .as_ref()
            .is_none_or(|(_, previous): &(Vec<u8>, FaultCase)| {
                case.observed_unix > previous.observed_unix
            })
        {
            latest = Some((bytes, case));
        }
    }
    latest
}

/// The terminal outcome of every frozen obligation, written once in the campaign directory: executed with the evidence that shows it, or the
/// typed reason it was not (blocked, deferred, never recorded). The first record stands: a later assembly cannot rewrite what an
/// earlier one settled.
pub(super) fn record_obligation_outcomes(
    campaign: &File,
    intent: &crate::autotune::research::ResearchIntentV1,
    binding: &super::CampaignBinding,
    binary: &str,
    cases: &[FaultCase],
) -> anyhow::Result<()> {
    use super::ObligationDisposition as Disposition;
    let plan = super::ObligationPlanV1::for_intent(intent)?;
    let obligations: Vec<Value> = plan
        .obligations
        .iter()
        .map(|obligation| {
            let executed = cases.iter().find(|case| case.class == obligation.case_id);
            let outcome = match (executed, obligation.disposition) {
                (Some(_), _) => "executed".to_owned(),
                (None, Disposition::BlockedNoLongAttemptAuthorization) => {
                    "blocked_no_long_attempt_authorization".to_owned()
                }
                (None, Disposition::BlockedNoComparableLongWorkUnit) => {
                    "blocked_no_comparable_long_work_unit".to_owned()
                }
                (None, Disposition::DeferredBudget) => "deferred_budget".to_owned(),
                (None, Disposition::FixtureOnly) => "fixture_not_recorded".to_owned(),
                (None, Disposition::ReuseEligibleStudy) => "no_eligible_study_evidence".to_owned(),
                (None, Disposition::DedicatedLongSlot) => {
                    // The slot's own terminal record says what became of it; none means it never ran.
                    match super::dedicated_slots::read_record(
                        campaign,
                        intent.uid,
                        &obligation.case_id,
                    ) {
                        Ok(Some(record)) => format!("dedicated_slot_{}", record.outcome),
                        Ok(None) => "dedicated_slot_not_executed".to_owned(),
                        Err(_) => "dedicated_slot_record_unreadable".to_owned(),
                    }
                }
            };
            json!({
                "case_id": obligation.case_id,
                "disposition": obligation.disposition,
                "outcome": outcome,
                "evidence_sha256": executed.map(|case| case.evidence_sha256.clone()),
            })
        })
        .collect();
    let record = json!({
        "schema": 1,
        "binary_sha256": binary,
        "intent_sha256": binding.intent_sha256,
        "boot_id": binding.boot_id,
        "obligation_plan_sha256": binding.obligation_plan_sha256,
        "obligations": obligations,
    });
    let bytes = serde_json::to_vec_pretty(&record)?;
    match write_new(campaign, OUTCOMES_FILE, &bytes) {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            // The first record stands, and only an exact agreement with it is accepted: an earlier settlement that differs in
            // any obligation, evidence digest, binary or binding is a conflict, never silently kept as if it were this one.
            let existing = crate::autotune::research::report_store::read_private(
                campaign,
                OUTCOMES_FILE,
                crate::syscall::geteuid(),
            )?;
            anyhow::ensure!(
                existing == bytes,
                "ObligationOutcomesConflictWithTheFirstSettlement"
            );
            Ok(())
        }
        other => other,
    }
}

/// Assemble from the campaign at `campaign` under `study_root`, for the binary `binary`. `Ok(true)` when a matrix was
/// written.
pub fn assemble_from_campaign(
    study_root: &Path,
    campaign: &Path,
    binary: &str,
    now: u64,
) -> anyhow::Result<bool> {
    // The campaign this matrix is for: its frozen intent, read from its own directory, the same one its probe records are read from.
    let campaign_dir = File::from(crate::syscall::open_dir_no_symlinks(campaign)?);
    let intent: crate::autotune::research::ResearchIntentV1 =
        serde_json::from_slice(&crate::autotune::research::report_store::read_private(
            &campaign_dir,
            "intent.json",
            crate::syscall::geteuid(),
        )?)?;
    let binding = super::CampaignBinding::of(&intent)?;
    let mut studies = files_in(&campaign.join("studies"));
    // A dedicated slot's launch tree holds the probes its own driver wrote, beside the studies'.
    studies.extend(
        files_in(&campaign.join(super::dedicated_slots::DIR))
            .into_iter()
            .filter(|path| path.extension().is_some_and(|ext| ext == "launch")),
    );
    let probes: Vec<_> = studies
        .iter()
        .flat_map(|study| files_in(study))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(PROBE_PREFIX))
        })
        .collect();
    let fixtures = files_in(&study_root.join(EVIDENCE_DIR));
    let (mut cases, mut missing) = (Vec::new(), Vec::new());
    let mut copies = Vec::new();
    for class in REQUIRED_CLASSES {
        let source = if DESTRUCTIVE_CLASSES.contains(&class) {
            &fixtures
        } else {
            &probes
        };
        match passing(source, class, binary, Some(&intent)) {
            Some((bytes, case)) => {
                copies.push((case.evidence_sha256.clone(), bytes));
                cases.push(case);
            }
            None => missing.push(class),
        }
    }
    record_obligation_outcomes(&campaign_dir, &intent, &binding, binary, &cases)?;
    let root = File::from(crate::syscall::open_dir_no_symlinks(study_root)?);
    if !missing.is_empty() {
        let note = json!({
            "schema": 1,
            "binary_sha256": binary,
            "have": cases.iter().map(|case| case.class.clone()).collect::<Vec<_>>(),
            "missing": missing,
        });
        write_new(
            &root,
            &format!("{NOTE_PREFIX}{now}.json"),
            &serde_json::to_vec_pretty(&note)?,
        )?;
        return Ok(false);
    }
    std::fs::create_dir_all(study_root.join(EVIDENCE_DIR))?;
    let evidence = File::from(crate::syscall::open_dir_no_symlinks(
        &study_root.join(EVIDENCE_DIR),
    )?);
    for (digest, bytes) in copies {
        let name = format!("{digest}.json");
        if !study_root.join(EVIDENCE_DIR).join(&name).exists() {
            crate::autotune::research::report_store::write_new_bounded(
                &evidence, &name, &bytes, MAX_RECORD,
            )?;
        }
    }
    let (fixture_cases, physical): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .partition(|case| case.mode == Mode::Fixture);
    fault_fixtures::assemble(study_root, binary, &binding, now, fixture_cases, physical)?;
    Ok(true)
}

#[cfg(test)]
#[path = "fault_assembly_tests.rs"]
mod all_tests;
