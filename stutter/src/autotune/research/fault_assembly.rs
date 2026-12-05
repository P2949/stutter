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

/// A cancellation or unresolved-launch record is tied back to the private intent, immutable schedule, and durable launch
/// request that actually exist in its study directory. Its fields alone are not accepted as their own provenance.
fn launch_binding_matches(path: &Path, class: &str, detail: &Value) -> bool {
    if ![
        "launch_cancellation_bounded",
        "focus_interruption_cancels_and_restores",
        "unresolved_launch_retains_ownership",
        "worker_denial_restores_without_write",
    ]
    .contains(&class)
    {
        return true;
    }
    let Some(study_path) = path.parent() else {
        return false;
    };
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
    if study_path
        .file_name()
        .and_then(|name| name.to_str())
        .is_none_or(|name| !funnel_study_sha256.starts_with(name))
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
        let Ok((_journal, active)) = crate::autotune::research::ResearchJournal::open_for_recovery(
            File::from(journal).into(),
            uid,
            schedule,
        ) else {
            return false;
        };
        return active.is_some_and(|recorded| recorded == slot);
    }
    let Ok(journal) = crate::syscall::openat_dir_nofollow(study.as_fd(), "journal") else {
        return false;
    };
    let Ok(journal) =
        crate::autotune::research::ResearchJournal::open(File::from(journal).into(), uid, schedule)
    else {
        return false;
    };
    journal
        .sealed_tries()
        .is_ok_and(|tries| tries.into_iter().any(|recorded| recorded == slot))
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

/// A passing record for `class`, only if the available history for that class is consistent. A later or
/// contradictory failure cannot be hidden by finding an earlier pass first.
fn passing(
    files: &[std::path::PathBuf],
    class: &str,
    binary: &str,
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
        let stands = record["class"] == class
            && record["mode"] == name
            && record["outcome"] == "passed"
            && record["binary_sha256"] == binary
            && (mode == Mode::Fixture
                || (semantics::reconstructed(class, &record).is_ok()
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

/// Assemble from the campaign at `campaign` under `study_root`, for the binary `binary`. `Ok(true)` when a matrix was
/// written.
pub fn assemble_from_campaign(
    study_root: &Path,
    campaign: &Path,
    binary: &str,
    now: u64,
) -> anyhow::Result<bool> {
    let probes: Vec<_> = files_in(&campaign.join("studies"))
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
        match passing(source, class, binary) {
            Some((bytes, case)) => {
                copies.push((case.evidence_sha256.clone(), bytes));
                cases.push(case);
            }
            None => missing.push(class),
        }
    }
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
    fault_fixtures::assemble(study_root, binary, now, fixture_cases, physical)?;
    Ok(true)
}

#[cfg(test)]
mod binding_tests {
    use std::{fs::File, os::unix::fs::PermissionsExt};

    use super::*;

    #[test]
    fn a_failed_fault_record_cannot_be_hidden_by_an_earlier_pass() {
        let root = tempfile::tempdir().unwrap();
        let class = "worker_death_tokens_settled";
        let binary = "a".repeat(64);
        for (name, outcome) in [("a-pass.json", "passed"), ("z-failure.json", "failed")] {
            std::fs::write(
                root.path().join(name),
                serde_json::to_vec(&json!({
                    "class": class,
                    "mode": "fixture",
                    "outcome": outcome,
                    "binary_sha256": binary,
                }))
                .unwrap(),
            )
            .unwrap();
        }

        let files = files_in(root.path());
        assert!(passing(&files, class, &binary).is_none());
    }

    fn private_file(path: &Path, bytes: &[u8]) {
        std::fs::write(path, bytes).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    #[test]
    fn a_cancel_record_must_reopen_its_exact_child_intent_schedule_and_launch_request() {
        use crate::autotune::research::{
            AttemptOutcome, AttemptRecord, ProtonSource, ResearchJournal,
        };

        let root = tempfile::tempdir().unwrap();
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
        intent.child_study_sha256 = Some("a".repeat(64));
        intent.tools.push(crate::autotune::research::ResearchTool {
            source: ProtonSource::ValveStable,
            identity_sha256: "9".repeat(64),
        });
        let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
        let study_path = root
            .path()
            .join(&intent.child_study_sha256.as_ref().unwrap()[..16]);
        std::fs::create_dir(&study_path).unwrap();
        std::fs::set_permissions(&study_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["journal", "dispatch"] {
            std::fs::create_dir(study_path.join(name)).unwrap();
            std::fs::set_permissions(
                study_path.join(name),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let intent_bytes = serde_json::to_vec(&intent).unwrap();
        private_file(&study_path.join("intent.json"), &intent_bytes);
        let journal_dir =
            crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap();
        let mut journal = ResearchJournal::open(journal_dir, intent.uid, schedule.clone()).unwrap();
        let slot = journal.start().unwrap();
        let dispatch =
            File::from(crate::syscall::open_dir_no_symlinks(&study_path.join("dispatch")).unwrap());
        let attempt_name = slot.dir_name();
        crate::syscall::mkdir_private_at(dispatch.as_fd(), &attempt_name).unwrap();
        let attempt = File::from(
            crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &attempt_name).unwrap(),
        );
        crate::autotune::research::dispatch_context::mark_launch_requested(&attempt).unwrap();
        let marker = crate::autotune::research::report_store::read_private(
            &attempt,
            "launch-requested",
            intent.uid,
        )
        .unwrap();
        journal
            .seal(AttemptRecord {
                slot: slot.clone(),
                outcome: AttemptOutcome::Failed {
                    code: "Cancelled".into(),
                },
            })
            .unwrap();
        drop(journal);
        let tool = intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .unwrap();
        let planned = serde_json::json!({
            "case_id": "launch_cancellation_bounded",
            "study_sha256": intent.digest().unwrap(),
            "funnel_study_sha256": intent.child_study_sha256,
            "context_sha256": slot.context_sha256,
            "slot_index": slot.index,
            "try": slot.attempt,
            "arm": slot.arm,
            "build_id": intent.build_id,
            "tool_identity_sha256": tool.identity_sha256,
            "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
            "boot_id": intent.boot_id,
            "source_sha256": intent.source_sha256,
            "policy_sha256": intent.policy_sha256
        });
        let detail = serde_json::json!({
            "planned": planned,
            "launch_request_sha256": stutter_core::hash::sha256_hex(&marker)
        });
        let probe = study_path.join("fault-probe-launch-cancellation.json");
        assert_eq!(detail["planned"]["study_sha256"], intent.digest().unwrap());
        assert_eq!(
            detail["planned"]["funnel_study_sha256"],
            intent.child_study_sha256.as_deref().unwrap()
        );
        assert_eq!(detail["planned"]["context_sha256"], slot.context_sha256);
        assert_eq!(
            detail["planned"]["tool_identity_sha256"],
            tool.identity_sha256
        );
        assert!(launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &detail
        ));
        let mut changed = detail.clone();
        changed["planned"]["tool_identity_sha256"] = serde_json::json!("0".repeat(64));
        assert!(!launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &changed
        ));
        changed = detail;
        changed["launch_request_sha256"] = serde_json::json!("0".repeat(64));
        assert!(!launch_binding_matches(
            &probe,
            "launch_cancellation_bounded",
            &changed
        ));
    }

    #[test]
    fn an_unresolved_record_must_reopen_the_exact_unsealed_started_attempt() {
        use crate::autotune::research::{ProtonSource, ResearchJournal};

        let root = tempfile::tempdir().unwrap();
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        intent.boot_id = crate::telemetry::identity::read_boot_id().unwrap();
        intent.child_study_sha256 = Some("b".repeat(64));
        intent.tools.push(crate::autotune::research::ResearchTool {
            source: ProtonSource::ValveStable,
            identity_sha256: "8".repeat(64),
        });
        let schedule = crate::autotune::research::driver::build_schedule(&intent).unwrap();
        let slot = schedule[0].clone();
        let study_path = root
            .path()
            .join(&intent.child_study_sha256.as_ref().unwrap()[..16]);
        std::fs::create_dir(&study_path).unwrap();
        std::fs::set_permissions(&study_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["journal", "dispatch"] {
            std::fs::create_dir(study_path.join(name)).unwrap();
            std::fs::set_permissions(
                study_path.join(name),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let intent_bytes = serde_json::to_vec(&intent).unwrap();
        private_file(&study_path.join("intent.json"), &intent_bytes);
        let journal_dir =
            crate::syscall::open_dir_no_symlinks(&study_path.join("journal")).unwrap();
        let mut journal = ResearchJournal::open(journal_dir, intent.uid, schedule).unwrap();
        assert_eq!(journal.start().unwrap(), slot);
        drop(journal); // A durable start with no seal is the unresolved ownership evidence.

        let dispatch =
            File::from(crate::syscall::open_dir_no_symlinks(&study_path.join("dispatch")).unwrap());
        let attempt_name = slot.dir_name();
        crate::syscall::mkdir_private_at(dispatch.as_fd(), &attempt_name).unwrap();
        let attempt = File::from(
            crate::syscall::openat_dir_nofollow(dispatch.as_fd(), &attempt_name).unwrap(),
        );
        crate::autotune::research::dispatch_context::mark_launch_requested(&attempt).unwrap();
        let marker = crate::autotune::research::report_store::read_private(
            &attempt,
            "launch-requested",
            intent.uid,
        )
        .unwrap();
        let tool = intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .unwrap();
        let detail = serde_json::json!({
            "planned": {
                "case_id": "unresolved_launch_retains_ownership",
                "study_sha256": intent.digest().unwrap(),
                "funnel_study_sha256": intent.child_study_sha256,
                "context_sha256": slot.context_sha256,
                "slot_index": slot.index,
                "try": slot.attempt,
                "arm": slot.arm,
                "build_id": intent.build_id,
                "tool_identity_sha256": tool.identity_sha256,
                "intent_sha256": stutter_core::hash::sha256_hex(&intent_bytes),
                "boot_id": intent.boot_id,
                "source_sha256": intent.source_sha256,
                "policy_sha256": intent.policy_sha256
            },
            "launch_request_sha256": stutter_core::hash::sha256_hex(&marker)
        });
        let probe = study_path.join("fault-probe-unresolved-launch.json");
        assert!(launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &detail
        ));
        let mut changed = detail;
        changed["planned"]["slot_index"] = serde_json::json!(slot.index + 1);
        assert!(!launch_binding_matches(
            &probe,
            "unresolved_launch_retains_ownership",
            &changed
        ));
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn put(dir: &Path, name: &str, record: &Value) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), serde_json::to_vec(record).unwrap()).unwrap();
    }

    #[test]
    fn a_matrix_is_written_only_from_a_passing_record_of_every_class() {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let campaign = root.path().join("campaign");
        let study = campaign.join("studies/one");
        let binary = "ab".repeat(32);
        let now = u64::try_from(crate::audit::unix_nanos_now() / 1_000_000_000).unwrap() + 5;
        for (index, class) in REQUIRED_CLASSES.iter().enumerate() {
            let fixture = DESTRUCTIVE_CLASSES.contains(class);
            let record = json!({ "class": class, "mode": if fixture { "fixture" } else { "physical" },
                "outcome": "passed", "binary_sha256": binary, "detail": semantics::passing_detail(class) });
            let (dir, name) = if fixture {
                (root.path().join(EVIDENCE_DIR), format!("f{index}.json"))
            } else {
                (study.clone(), format!("{PROBE_PREFIX}{index}.json"))
            };
            put(&dir, &name, &record);
        }
        // The worker's own history beside the probes: it applied once, on the game, and never touched the bystander.
        let history = |process: (u32, u64)| {
            let mut export = crate::autotune::research::evidence_producers::WorkerExport::default();
            export.transaction(
                "tx",
                "cpu-affinity-profile:g",
                process,
                (1_100, 1_101, 1_104),
            );
            serde_json::to_vec(export.records()).unwrap()
        };
        let archive = study.join(crate::autotune::research::worker_provenance::FILE);
        // Without the history the bystander record cannot be cross-checked, so there is no matrix.
        let missing = assemble_from_campaign(root.path(), &campaign, &binary, now).unwrap();
        assert!(!missing);
        // A history in which the worker issued a transaction for the bystander contradicts the record.
        std::fs::write(&archive, history((7, 70))).unwrap();
        assert!(!assemble_from_campaign(root.path(), &campaign, &binary, now + 2).unwrap());
        std::fs::write(&archive, history((100, 50))).unwrap();
        // Fabricated physical G6 records without child intent, schedule, journal and launch request
        // must not complete the matrix even when every JSON field claims PASS.
        assert!(!assemble_from_campaign(root.path(), &campaign, &binary, now + 4).unwrap());
        assert!(
            crate::autotune::research::fault_matrix::gate_status(root.path(), &binary, now + 4)
                .is_err()
        );
        // Another binary's records count for nothing.
        let other = tempfile::tempdir().unwrap();
        std::fs::set_permissions(other.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        assert!(!assemble_from_campaign(other.path(), &campaign, &binary, now).unwrap());
        assert!(
            !assemble_from_campaign(root.path(), &campaign, &"cd".repeat(32), now + 1).unwrap()
        );
        assert!(
            other
                .path()
                .join(format!("{NOTE_PREFIX}{now}.json"))
                .is_file()
        );
    }
}
