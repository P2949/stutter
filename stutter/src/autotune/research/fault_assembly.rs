//! The fault matrix assembled by the campaign itself from verified records, with nothing for anyone to put together by
//! hand: the benign classes from the campaign's own probe records beside its studies, the destructive ones from fixture
//! evidence already beside the study root. A receipt is written only when it would attest; otherwise a note says which
//! classes have no passing record, and nothing is called a matrix.

use std::{fs::File, os::unix::fs::MetadataExt, path::Path};

use serde_json::{Value, json};

use super::{
    DESTRUCTIVE_CLASSES, EVIDENCE_DIR, FaultCase, Mode, Outcome, REQUIRED_CLASSES, fault_fixtures,
    semantics,
};
use crate::autotune::research::report_store::write_new;

const PROBE_PREFIX: &str = "fault-probe-";
const NOTE_PREFIX: &str = "fault-assembly-";
const MAX_RECORD: u64 = 256 * 1024;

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
                    "action_id": entry["action_id"] })
            })
            .collect();
        record["detail"]["worker_history"] = Value::Array(compact);
    }
    record
}

/// The first record of `class` among `files` that passed, for this binary, in the mode its class needs.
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
    files.iter().find_map(|path| {
        let (mut bytes, record, observed_unix) = record_at(path)?;
        let record = with_worker_history(class, record, path.parent());
        let stands = record["class"] == class
            && record["mode"] == name
            && record["outcome"] == "passed"
            && record["binary_sha256"] == binary
            && (mode == Mode::Fixture || semantics::reconstructed(class, &record).is_ok());
        if mode == Mode::Physical {
            bytes = serde_json::to_vec_pretty(&record).ok()?;
        }
        stands.then(|| {
            let case = FaultCase {
                class: class.to_owned(),
                mode,
                outcome: Outcome::Passed,
                evidence_sha256: stutter_core::hash::sha256_hex(&bytes),
                observed_unix,
            };
            (bytes, case)
        })
    })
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
            write_new(&evidence, &name, &bytes)?;
        }
    }
    let (fixture_cases, physical): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .partition(|case| case.mode == Mode::Fixture);
    fault_fixtures::assemble(study_root, binary, now, fixture_cases, physical)?;
    Ok(true)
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
        assert!(assemble_from_campaign(root.path(), &campaign, &binary, now).unwrap());
        assert_eq!(
            crate::autotune::research::fault_matrix::gate_status(root.path(), &binary, now),
            Ok(())
        );
        // One class without a record: a note, not a matrix. Another binary's records count for nothing.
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
