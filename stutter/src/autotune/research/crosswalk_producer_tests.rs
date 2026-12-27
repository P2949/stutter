use std::os::unix::fs::PermissionsExt;

use serde_json::{Value, json};

use super::*;
use crate::autotune::research::{
    crosswalk_evidence::{observations_from, verified},
    newest_record::{Newest, newest},
};

const CAMPAIGN: &str = "abababababababababababababababababababababababababababababababab";

struct Campaign {
    dir: tempfile::TempDir,
    file: File,
    uid: u32,
}

fn campaign() -> Campaign {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(dir.path()).unwrap();
    Campaign {
        dir,
        file,
        uid: crate::syscall::geteuid(),
    }
}

fn child(campaign: &Campaign, name: &str, rows: Vec<Value>) {
    let dir = campaign.dir.path().join("studies").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for path in [campaign.dir.path().join("studies"), dir.clone()] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &dir,
        WINDOWS_FILE,
        &rows,
    );
}

fn window(psi: u64, gpu: u64, freq: u64) -> Value {
    json!({ "started_unix": 1_000, "ended_unix": 1_100, "psi_samples": psi, "gpu_samples": gpu, "cpu_freq_samples": freq })
}

fn observed(campaign: &Campaign) -> Option<Vec<String>> {
    let Newest::Found(record) =
        newest::<Value>(campaign.dir.path(), "crosswalk-observations", |_| 0)
    else {
        return None;
    };
    // What the report does with it: every row's evidence reopens and verifies.
    let checked = verified(Some(&record), &campaign.file, campaign.uid, CAMPAIGN)
        .expect("the evidence reopens");
    Some(
        observations_from(Some(&checked))
            .unwrap()
            .into_keys()
            .collect(),
    )
}

#[test]
fn only_the_dossiers_every_attempt_really_received_are_observed_and_their_evidence_reopens() {
    let c = campaign();
    child(
        &c,
        "0123456789abcdef",
        vec![window(50, 50, 50), window(50, 50, 50)],
    );
    child(&c, "fedcba9876543210", vec![window(50, 50, 50)]);
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    assert_eq!(
        observed(&c),
        Some(vec!["5.13".into(), "5.17".into(), "5.22".into()])
    );
    // Producing again changes nothing (write-once, the same content-named artifacts).
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&c).unwrap().len(), 3);
}

#[test]
fn a_single_attempt_short_of_the_floor_or_a_campaign_with_no_windows_observes_nothing_for_that_dossier()
 {
    let c = campaign();
    // One window never saw CPU frequency events: that dossier is not observed; the others are.
    child(
        &c,
        "0123456789abcdef",
        vec![window(50, 50, 50), window(50, 50, 9)],
    );
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&c), Some(vec!["5.13".into(), "5.22".into()]));
    // No windows at all: no record, not an empty one.
    let none = campaign();
    produce(&none.file, none.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&none), None);
    // Nothing reached the floor: no record.
    let thin = campaign();
    child(&thin, "0123456789abcdef", vec![window(1, 1, 1)]);
    produce(&thin.file, thin.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&thin), None);
    // Evidence for another campaign does not verify: the artifacts name the campaign they were produced for.
    let record = match newest::<Value>(c.dir.path(), "crosswalk-observations", |_| 0) {
        Newest::Found(record) => record,
        other => panic!("{other:?}"),
    };
    assert!(verified(Some(&record), &c.file, c.uid, &"cd".repeat(32)).is_err());
}

#[test]
fn a_window_that_claims_zero_psi_samples_never_observes_the_pressure_dossier() {
    let c = campaign();
    // Every other channel looked enough times; PSI reports none (a forged or broken zero).
    child(
        &c,
        "0123456789abcdef",
        vec![window(0, 50, 50), window(0, 50, 50)],
    );
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    let seen = observed(&c).expect("the other dossiers were observed");
    assert!(!seen.contains(&"5.22".to_owned()), "{seen:?}");
    assert!(seen.contains(&"5.13".to_owned()), "{seen:?}");
}

/// In a real campaign the study directory holds one subdirectory per campaign, and the producer writes the record
/// there. The report must read it from that same directory: looking in the study directory above it finds nothing.
#[test]
fn the_report_reads_the_observation_record_from_the_campaign_directory_the_producer_wrote_it_in() {
    let study = tempfile::tempdir().unwrap();
    std::fs::set_permissions(study.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let sub = study.path().join(&CAMPAIGN[..16]);
    std::fs::create_dir(&sub).unwrap();
    std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    let inside = Campaign {
        dir: tempfile::tempdir().unwrap(),
        file: File::open(&sub).unwrap(),
        uid: crate::syscall::geteuid(),
    };
    // Children's windows live under the campaign directory, as in production.
    let children = sub.join("studies").join("0123456789abcdef");
    std::fs::create_dir_all(&children).unwrap();
    for path in [sub.join("studies"), children.clone()] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    crate::autotune::research::resident_observer::archive::rewrite_for_test(
        &children,
        WINDOWS_FILE,
        &[window(50, 50, 50), window(50, 50, 50)],
    );
    produce(&inside.file, inside.uid, CAMPAIGN).unwrap();
    // The study directory above holds no record: the earlier lookup there could never find it.
    assert!(matches!(
        newest::<Value>(study.path(), "crosswalk-observations", |_| 0),
        Newest::None
    ));
    let record = crate::autotune::research::crosswalk_evidence::observed_in(
        &inside.file,
        inside.uid,
        CAMPAIGN,
    );
    let rows = record["rows"].as_array().expect("the record is found");
    assert_eq!(rows.len(), 3);
}

/// A child whose window file is present but cannot be read whole is a gap in the coverage, never silently skipped; and
/// the evidence names the raw window file of every child it read, so a changed window breaks the observation.
#[test]
fn an_unreadable_child_window_file_is_an_error_and_the_evidence_names_the_files_it_read() {
    let c = campaign();
    child(&c, "0123456789abcdef", vec![window(50, 50, 50)]);
    // A second child whose window file is not a list of windows.
    let broken = c.dir.path().join("studies").join("fedcba9876543210");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::set_permissions(&broken, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = broken.join(WINDOWS_FILE);
    std::fs::write(&file, b"not windows").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert!(produce(&c.file, c.uid, CAMPAIGN).is_err());
    assert_eq!(
        observed(&c),
        None,
        "nothing is observed from a partial read"
    );
    // With the broken child gone the evidence is produced and names the one raw file it read.
    std::fs::remove_dir_all(&broken).unwrap();
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    let record = match newest::<Value>(c.dir.path(), "crosswalk-observations", |_| 0) {
        Newest::Found(record) => record,
        other => panic!("{other:?}"),
    };
    let digest = record["rows"][0]["evidence_sha256"].as_str().unwrap();
    let artifact: Value = serde_json::from_slice(
        &std::fs::read(
            c.dir
                .path()
                .join(format!("crosswalk-evidence-{digest}.json")),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(artifact["sources"][0]["child"], "0123456789abcdef");
    assert_eq!(artifact["sources"].as_array().unwrap().len(), 1);
}

#[test]
fn the_host_facts_are_observed_only_when_every_attempt_looked_at_them_enough_times() {
    let c = campaign();
    let host = |topology: u64, numa: u64, memory: u64| {
        json!({ "started_unix": 1_000, "ended_unix": 1_100, "topology_samples": topology,
                "single_numa_samples": numa, "memory_guard_samples": memory })
    };
    child(
        &c,
        "0123456789abcdef",
        vec![host(20, 20, 20), host(20, 9, 20)],
    );
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    // The second attempt saw one node too few times: 5.19 is not observed; 5.9 and 5.20 are.
    let mut seen = observed(&c).unwrap();
    seen.sort();
    assert_eq!(seen, ["5.20", "5.9"]);
}

/// A host file that could be read is recorded as inventory, never as a direct observation of an effect.
#[test]
fn host_file_readings_are_inventory_and_event_streams_are_direct() {
    let c = campaign();
    child(
        &c,
        "0123456789abcdef",
        vec![
            json!({ "started_unix": 1_000, "ended_unix": 1_100, "topology_samples": 20, "psi_samples": 50 }),
        ],
    );
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    let Newest::Found(record) = newest::<Value>(c.dir.path(), "crosswalk-observations", |_| 0)
    else {
        panic!("a record is written");
    };
    let checked = verified(Some(&record), &c.file, c.uid, CAMPAIGN).unwrap();
    let quality: std::collections::BTreeMap<String, String> = checked["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["id"].as_str().unwrap().to_owned(),
                row["source_quality"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(quality["5.9"], "inventory");
    assert_eq!(quality["5.22"], "direct");
}

#[test]
fn every_inventory_reading_says_what_it_does_not_show_and_no_direct_one_does() {
    for (_, provider, _) in PRODUCED {
        assert_eq!(
            does_not_show(provider).is_some(),
            source_quality(provider) == "inventory",
            "{provider}"
        );
    }
}

#[test]
fn a_child_that_cannot_be_opened_as_a_directory_is_a_gap_but_a_stray_file_is_not_a_child() {
    let campaign = campaign();
    child(&campaign, "a", vec![window(40, 0, 0)]);
    let studies = campaign.dir.path().join("studies");
    // a file among the children holds no windows
    std::fs::write(studies.join("note.txt"), b"x").unwrap();
    assert!(raw(&campaign.file, campaign.uid).unwrap().is_some());
    // a link where a child directory belongs may hide windows: refused, not skipped
    std::os::unix::fs::symlink(campaign.dir.path(), studies.join("b")).unwrap();
    assert!(raw(&campaign.file, campaign.uid).is_err());
}

/// A campaign with no `studies` directory kept no windows; one whose `studies` cannot be opened as a directory may hide
/// them and is an error, not an absence (A48-07).
#[test]
fn a_missing_studies_directory_is_absence_but_an_unopenable_one_is_an_error() {
    let campaign = campaign();
    let studies = campaign.dir.path().join("studies");
    let _ = std::fs::remove_dir_all(&studies);
    assert!(raw(&campaign.file, campaign.uid).unwrap().is_none());
    // a link where the directory belongs
    std::os::unix::fs::symlink(campaign.dir.path(), &studies).unwrap();
    assert!(raw(&campaign.file, campaign.uid).is_err());
    std::fs::remove_file(&studies).unwrap();
    // a plain file where the directory belongs
    std::fs::write(&studies, b"x").unwrap();
    assert!(raw(&campaign.file, campaign.uid).is_err());
}

/// What the writer accepts the producer reads: a child whose windows together pass what may be held decoded at once
/// still observes, and every window of it still counts.
#[test]
fn an_archive_too_large_to_hold_whole_is_still_read_to_its_last_window() {
    use crate::autotune::research::resident_observer::archive::MAX_MATERIALIZED_BYTES;
    let pad = "x".repeat(27 * 1024 * 1024);
    let large = |freq: u64| {
        let mut row = window(50, 50, freq);
        row["pad"] = Value::from(pad.as_str());
        row
    };
    assert!(5 * pad.len() as u64 > MAX_MATERIALIZED_BYTES);
    let c = campaign();
    let mut rows: Vec<Value> = (0..4).map(|_| large(50)).collect();
    rows.push(large(0));
    child(&c, "0123456789abcdef", rows);

    produce(&c.file, c.uid, CAMPAIGN).unwrap();

    assert_eq!(observed(&c), Some(vec!["5.13".into(), "5.22".into()]));
}

/// Seals a completed long session for `slot` as the child's evidence.
fn completed(campaign: &Campaign, name: &str, slot: u32) {
    let dir = campaign
        .dir
        .path()
        .join("studies")
        .join(name)
        .join("evidence");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let session = json!({
        "unit_id": "unit", "definition_sha256": "d".repeat(64), "started_unix": 1_000, "ended_unix": 1_100,
        "measurement_started_ms": 0, "measurement_ended_ms": 1, "settlement_started_ms": 1,
        "settled_at_ms": 1, "process": {"pid": 7, "start_ticks": 70, "uid": 1_000},
        "phases": [], "max_poll_gap_seconds": null, "input": null, "settled": true,
    });
    let item = json!({ "schema_version": 1, "slot_index": slot, "average_fps": 1.0, "long_session": session });
    let item: crate::autotune::research::report::AttemptEvidenceV1 =
        serde_json::from_value(item).unwrap();
    let attempt = crate::autotune::research::AttemptSlot {
        study_sha256: "a".repeat(64),
        context_sha256: "b".repeat(64),
        index: slot,
        arm: crate::autotune::research::ProtonSource::Ge,
        attempt: 0,
    };
    crate::autotune::research::report_store::write_evidence(
        &File::open(&dir).unwrap(),
        &attempt,
        &item,
    )
    .unwrap();
}

#[test]
fn a_completed_attempt_no_window_covers_is_not_stood_for_by_another_child() {
    let c = campaign();
    let mut row = window(50, 50, 50);
    row["attempt"] = json!(0);
    child(&c, "0123456789abcdef", vec![row.clone()]);
    completed(&c, "0123456789abcdef", 0);
    // The second child completed two attempts and only the first left a window.
    child(&c, "fedcba9876543210", vec![row]);
    completed(&c, "fedcba9876543210", 0);
    completed(&c, "fedcba9876543210", 1);
    produce(&c.file, c.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&c), None);

    // And one whose window file is gone altogether, as if it had never measured.
    let lost = campaign();
    child(&lost, "0123456789abcdef", vec![window(50, 50, 50)]);
    let other = lost.dir.path().join("studies/fedcba9876543210");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::set_permissions(&other, std::fs::Permissions::from_mode(0o700)).unwrap();
    completed(&lost, "fedcba9876543210", 0);
    produce(&lost.file, lost.uid, CAMPAIGN).unwrap();
    assert_eq!(observed(&lost), None);
}
