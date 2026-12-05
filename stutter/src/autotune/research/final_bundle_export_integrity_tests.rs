#[test]
fn a_file_that_cannot_be_read_refuses_the_whole_copy_without_its_content() {
    let files = vec![("report.json", b"{not json /home/playerone".to_vec())];
    let refused = build(&files, &local()).unwrap_err();
    assert_eq!(refused["refused"][0]["file"], "report.json");
    assert!(!refused.to_string().contains("playerone"));
}

/// Every file of a real bundle, the embedded integration ledger and crosswalk included, can be copied: a copy that is
/// always refused would be no export at all.
#[test]
fn a_whole_bundle_with_its_embedded_ledgers_is_not_refused() {
    let files = full_bundle();
    let local = Local {
        user: "player".into(),
        host: "desktop".into(),
    };
    let copy = build(&files, &local).unwrap_or_else(|why| panic!("{why}"));
    // Every bundle file but the manifest, with the copy's own index and sums.
    assert_eq!(copy.len(), files.len() - 1 + 2);
}

#[test]
fn a_copy_whose_hashes_agree_but_whose_schema_does_not_is_not_verified() {
    use std::os::unix::fs::PermissionsExt;
    let files = full_bundle();
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-8899aabbccddeeff", &files, &local()).unwrap();
    let path = root.path().join("export-8899aabbccddeeff");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();
    // A key outside the file's schema, with the sums rewritten to match: the hashes agree and the copy is still refused.
    let tampered = serde_json::to_vec(&json!({
        "basis": crate::autotune::research::final_bundle::feature::allowlist::RESTORE_BASIS,
        "restoration_verified": true,
        "extra": 1
    }))
    .unwrap();
    std::fs::remove_file(path.join("restore-proof.json")).unwrap();
    std::fs::write(path.join("restore-proof.json"), &tampered).unwrap();
    let sums = std::fs::read_to_string(path.join(SUMS)).unwrap();
    let sums: String = sums
        .lines()
        .map(|line| {
            if line.ends_with("  restore-proof.json") {
                format!(
                    "{}  restore-proof.json\n",
                    stutter_core::hash::sha256_hex(&tampered)
                )
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    std::fs::write(path.join(SUMS), sums).unwrap();
    assert!(verify(&copy, uid, &local()).is_err());
}

#[test]
fn a_hash_consistent_nested_type_tamper_is_not_verified() {
    use std::os::unix::fs::PermissionsExt;
    let files = full_bundle();
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-1122334455667788", &files, &local()).unwrap();
    let path = root.path().join("export-1122334455667788");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();

    let name = "verify-result.json";
    let original = std::fs::read(path.join(name)).unwrap();
    let mut value: Value = serde_json::from_slice(&original).unwrap();
    value["gates"] = json!([{ "gate": "G4", "accepted": true, "blockers": [] }]);
    value["gates"][0]["accepted"] = json!("yes");
    let changed = serde_json::to_vec_pretty(&value).unwrap();
    std::fs::write(path.join(name), &changed).unwrap();
    let sums = std::fs::read_to_string(path.join(SUMS)).unwrap();
    let sums: String = sums
        .lines()
        .map(|line| {
            if line.ends_with(&format!("  {name}")) {
                format!("{}  {name}\n", stutter_core::hash::sha256_hex(&changed))
            } else {
                format!("{line}\n")
            }
        })
        .collect();
    std::fs::write(path.join(SUMS), sums).unwrap();
    assert!(verify(&copy, uid, &local()).is_err());
}

#[test]
fn a_copy_with_matching_hashes_and_index_still_requires_every_file() {
    let root = tempfile::tempdir().unwrap();
    let files = full_bundle();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-aabbccddeeff0011", &files, &local()).unwrap();
    let path = root.path().join("export-aabbccddeeff0011");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();

    let removed = "restore-proof.json";
    std::fs::remove_file(path.join(removed)).unwrap();
    let mut index: Value =
        serde_json::from_slice(&std::fs::read(path.join(INDEX)).unwrap()).unwrap();
    index["files"]
        .as_array_mut()
        .unwrap()
        .retain(|name| name != removed);
    std::fs::write(path.join(INDEX), serde_json::to_vec(&index).unwrap()).unwrap();
    let sums = std::fs::read_to_string(path.join(SUMS)).unwrap();
    let sums: String = sums
        .lines()
        .filter(|line| !line.ends_with(removed))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(path.join(SUMS), sums).unwrap();
    assert!(verify(&copy, uid, &local()).is_err());
}

#[test]
fn a_refused_copy_is_a_typed_failure_the_caller_must_carry() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    let refused = [("notes.json", b"{}".to_vec())];
    let error = beside(&dir, &refused, "bundle-0000111122223333".into()).unwrap_err();
    assert!(format!("{error:#}").contains("RedactedExportNotMade"));
    let fine = full_bundle();
    assert_eq!(
        beside(&dir, &fine, "bundle-4444555566667777".into()).unwrap(),
        "bundle-4444555566667777"
    );
}

#[test]
fn a_report_that_is_not_the_typed_report_is_not_copied() {
    let good = vec![("report.json", serde_json::to_vec(&typed_report()).unwrap())];
    assert!(build(&good, &local()).is_ok());
    let mut stray = typed_report();
    stray["note"] = json!("anything");
    let refused = build(
        &[("report.json", serde_json::to_vec(&stray).unwrap())],
        &local(),
    )
    .unwrap_err();
    assert!(refused.to_string().contains("typed campaign report"));
    let mut wrong = typed_report();
    wrong["attempts_sealed"] = json!("many");
    assert!(
        build(
            &[("report.json", serde_json::to_vec(&wrong).unwrap())],
            &local()
        )
        .is_err()
    );
    let mut nested = typed_report();
    nested["arms"] = json!([{ "source": "x", "path": "/home/playerone/x" }]);
    assert!(
        build(
            &[("report.json", serde_json::to_vec(&nested).unwrap())],
            &local()
        )
        .is_err()
    );

    let mut unlisted_outcome = typed_report();
    unlisted_outcome["arms"] = json!([{
        "source": "valve_stable",
        "status": "opaque-private-value",
        "pairs": 0,
        "mean_effect_percent": null,
        "ci_low_percent": null,
        "ci_high_percent": null,
        "rule_sha256": null,
    }]);
    assert!(!schema_holds(
        "report.json",
        &serde_json::to_vec(&unlisted_outcome).unwrap()
    ));
    unlisted_outcome["arms"][0]["status"] = json!("refused_TooFewPairs");
    assert!(schema_holds(
        "report.json",
        &serde_json::to_vec(&unlisted_outcome).unwrap()
    ));
}

/// A file with a fixed shape must be an object: a list, a number or a string in its place is refused, not waved through
/// because it has no keys to check.
#[test]
fn a_fixed_shape_file_that_is_not_an_object_does_not_hold_its_schema() {
    for name in [
        "restore-proof.json",
        "crosswalk-34.json",
        "source-integrity.json",
    ] {
        for wrong in ["[]", "7", "\"text\"", "null", "{}"] {
            assert!(!schema_holds(name, wrong.as_bytes()), "{name}: {wrong}");
        }
    }
}
use super::*;
