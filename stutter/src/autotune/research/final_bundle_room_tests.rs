use std::fs::File;

use super::{
    tests::{response, typed_report},
    write_within,
};

#[test]
fn a_bundle_is_not_written_when_the_evidence_cap_has_no_room_for_it_and_its_copy() {
    use std::{cell::Cell, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = File::open(dir.path()).unwrap();
    let refuse = |_: u64| Err(anyhow::anyhow!("evidence cap"));
    assert!(write_within(&handle, &typed_report(), &response(), &refuse).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let asked = Cell::new(0);
    let allow = |bytes: u64| {
        asked.set(bytes);
        Ok(())
    };
    write_within(&handle, &typed_report(), &response(), &allow).unwrap();
    assert!(asked.get() > 0, "a new bundle asks for room");
    write_within(&handle, &typed_report(), &response(), &allow).unwrap();
    assert_eq!(asked.get(), 0, "a bundle already there costs nothing more");
}

/// The room asked for is what the bundle and its redacted copy will occupy, to the byte, and an existing bundle whose
/// copy is missing is charged for the copy alone.
#[test]
fn the_room_asked_for_is_the_exact_size_of_what_will_be_written() {
    use std::{cell::Cell, os::unix::fs::PermissionsExt};
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = File::open(dir.path()).unwrap();
    let asked = Cell::new(u64::MAX);
    let allow = |bytes: u64| {
        asked.set(bytes);
        Ok(())
    };
    let size_of = |prefix: &str| -> u64 {
        std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with(prefix))
            .flat_map(|entry| std::fs::read_dir(entry.path()).unwrap().flatten())
            .map(|file| file.metadata().unwrap().len())
            .sum()
    };
    let first = asked_for(&handle, &allow, &asked);
    let (bundle, export) = (size_of("bundle-"), size_of("export-"));
    assert!(bundle > 0 && export > 0);
    assert_eq!(first, bundle + export);
    // The copy goes missing: only it is asked for again, and exactly.
    for entry in std::fs::read_dir(dir.path()).unwrap().flatten() {
        if entry.file_name().to_string_lossy().starts_with("export-") {
            std::fs::remove_dir_all(entry.path()).unwrap();
        }
    }
    assert_eq!(asked_for(&handle, &allow, &asked), export);
}

fn asked_for(
    handle: &File,
    allow: &dyn Fn(u64) -> anyhow::Result<()>,
    asked: &std::cell::Cell<u64>,
) -> u64 {
    write_within(handle, &typed_report(), &response(), allow).unwrap();
    asked.get()
}

/// A refused bundle ends a campaign as unverifiable, so the rows of a long campaign (each child's receipts list every
/// second that had frames) must be written, copied redacted and read back.
#[test]
fn a_long_campaigns_bundle_is_written_and_verified_with_every_childs_frame_seconds() {
    use std::os::unix::fs::PermissionsExt;

    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = std::fs::File::open(dir.path()).unwrap();
    // The observer's own receipt shape: the redacted copy takes no other.
    let receipts: Vec<_> = (0..40)
        .map(
            |attempt| crate::autotune::research::telemetry_observer::AttemptTelemetry {
                attempt: Some(attempt),
                pid: 7.into(),
                start_ticks: 9,
                uid: 1000,
                frames: 180 * 120,
                delivered_frames: 180 * 120,
                old_epoch_frames: 0,
                unplaced_rows: 0,
                replayed_rows: 0,
                source_bound_to_game: true,
                dropped_frames: 0,
                unexplained_gaps: 0,
                source_healthy: true,
                snapshots: 1,
                source_epochs: 1,
                source_generation: None,
                frame_seconds: (0..180).map(|n| (1_800_000_000 + n, 120)).collect(),
                frame_seconds_truncated: false,
                competing_targets: 0,
                clock_alignment_ns: Some(1),
                frame_verdict: "Eligible",
            },
        )
        .collect();
    let mut full = response();
    full["child_reports"] = json!({
        "children": [{
            "study": "1111111111111111", "reconstruction": true, "raw_files_verified": true, "problem": null,
            "telemetry_receipts": receipts, "completed_attempts": [], "completed_processes": []
        }],
        "missing": []
    });
    let files = super::build(&typed_report(), &full);
    assert!(files.iter().any(|(_, bytes)| bytes.len() > 256 * 1024));
    let name = write_within(&handle, &typed_report(), &full, &|_| Ok(())).unwrap();
    // What an earlier build's replay left behind is cleared by the next one.
    let left = dir.path().join(&name).join(".report.json.tmp");
    std::fs::write(&left, b"{").unwrap();
    std::fs::set_permissions(&left, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        write_within(&handle, &typed_report(), &full, &|_| Ok(())).unwrap(),
        name
    );
    assert!(!left.exists());
    super::verify_written(
        &handle,
        crate::syscall::geteuid(),
        &typed_report(),
        &full,
        &name,
    )
    .unwrap();
}
