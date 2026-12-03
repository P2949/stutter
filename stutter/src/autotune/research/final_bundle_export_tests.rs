use serde_json::json;

use super::{super::super::tests::typed_report, *};

fn local() -> Local {
    Local {
        user: "playerone".into(),
        host: "gamingbox".into(),
    }
}

#[test]
fn private_things_are_replaced_and_provenance_is_kept() {
    let text = "ran /home/playerone/Games/result/summary.json on gamingbox by playerone <p@mail.org> \
                with /nix/store/abc-proton/files, account 76561198000000001, unit stutter@playerone.service, \
                socket /run/user/1000/stutter.sock";
    let out = redact_text(text, &local());
    for gone in [
        "/home/",
        "playerone",
        "gamingbox",
        "mail.org",
        "76561198000000001",
        "/run/user/",
    ] {
        assert!(!out.contains(gone), "{gone}: {out}");
    }
    assert!(out.contains("<HOME>/summary.json"), "{out}");
    assert!(out.contains("/nix/store/abc-proton/files"), "{out}");
    assert!(
        out.contains("stutter@<USER>.service") || out.contains(".service"),
        "{out}"
    );
    assert!(findings(&out, &local()).is_empty(), "{out}");
    // A word that merely contains a local name is another word.
    assert_eq!(redact_text("playerones", &local()), "playerones");
}

#[test]
fn a_copy_replaces_secrets_and_identities_by_key_and_verifies() {
    let report = json!({
        "boot_id": "0f3c", "session_id": "s-1", "argv": ["steam", "-x"], "rollback_token": { "k": "v" },
        "tokens": 0, "path": "/home/playerone/a/b.txt", "sha256": "ab12", "pid": 4321, "uid": 1000, "frames": 4321
    });
    let files = [("report.json", serde_json::to_vec(&report).unwrap())];
    // The redaction by key is judged on its own; the schema of report.json is judged in the other tests.
    let redacted: serde_json::Value =
        serde_json::from_slice(&redacted("report.json", &files[0].1, &local()).unwrap()).unwrap();
    assert_eq!(redacted["boot_id"], "<BOOT>");
    assert_eq!(redacted["session_id"], "<SESSION>");
    assert_eq!(redacted["argv"], "<COMMAND>");
    assert_eq!(redacted["rollback_token"], "<SECRET>");
    assert_eq!(redacted["tokens"], 0);
    assert_eq!(redacted["path"], "<HOME>/b.txt");
    assert_eq!(redacted["sha256"], "ab12");
    // Process and user numbers identify this machine; a measurement is not an identifier.
    assert_eq!(redacted["pid"], "<ID>");
    assert_eq!(redacted["uid"], "<ID>");
    assert_eq!(redacted["frames"], 4321);

    let files = vec![
        ("report.json", serde_json::to_vec(&typed_report()).unwrap()),
        ("campaign-summary.md", b"on gamingbox".to_vec()),
        ("manifest-and-hashes.txt", b"unredacted".to_vec()),
    ];
    let copy = build(&files, &local()).unwrap();
    let names: Vec<&str> = copy.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["report.json", "campaign-summary.md", INDEX, SUMS]);
    // Written beside the bundle it verifies; an altered copy does not.
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-0011223344556677", &files, &local()).unwrap();
    let path = root.path().join("export-0011223344556677");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();
    // Published once and whole: no staging directory is left, and publishing again accepts only the same copy.
    assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    write(&dir, "bundle-0011223344556677", &files, &local()).unwrap();
    let extra = path.join("extra.json");
    std::fs::write(&extra, b"{}").unwrap();
    assert!(verify(&copy, uid, &local()).is_err(), "an extra file");
    assert!(write(&dir, "bundle-0011223344556677", &files, &local()).is_err());
    std::fs::remove_file(&extra).unwrap();
    std::fs::write(path.join("campaign-summary.md"), b"altered").unwrap();
    assert!(verify(&copy, uid, &local()).is_err());
    std::fs::remove_file(path.join("campaign-summary.md")).unwrap();
    assert!(verify(&copy, uid, &local()).is_err(), "a missing file");
}

#[test]
fn a_key_outside_a_files_own_schema_refuses_the_copy() {
    let report = vec![(
        "report.json",
        br#"{"schema_version": 1, "stray": 2}"#.to_vec(),
    )];
    assert!(build(&report, &local()).is_err());
    let known = vec![(
        "restore-proof.json",
        br#"{"basis": "x", "restoration_verified": true}"#.to_vec(),
    )];
    assert!(build(&known, &local()).is_ok());
    let extra = vec![(
        "restore-proof.json",
        br#"{"basis": "x", "restoration_verified": true, "note_to_self": "hi"}"#.to_vec(),
    )];
    let refused = build(&extra, &local()).unwrap_err();
    assert_eq!(
        refused["refused"][0]["found"][0],
        "a key outside the file's schema"
    );
}

#[test]
fn a_verdict_value_outside_its_closed_set_refuses_the_copy() {
    let good = vec![(
        "verify-result.json",
        br#"{"disposition": "Qualified", "gates": [{"gate": "G4", "accepted": true}]}"#.to_vec(),
    )];
    assert!(build(&good, &local()).is_ok());
    for bad in [
        r#"{"disposition": "Qualified/home/x"}"#,
        r#"{"disposition": "Qualified", "gates": [{"gate": "my notes"}]}"#,
    ] {
        let refused =
            build(&[("verify-result.json", bad.as_bytes().to_vec())], &local()).unwrap_err();
        assert_eq!(
            refused["refused"][0]["found"][0], "a value outside the file's schema",
            "{bad}"
        );
    }
}

#[test]
fn an_unlisted_file_a_numeric_secret_or_a_climbing_path_is_not_copied() {
    let extra = vec![("notes.json", b"{}".to_vec())];
    let refused = build(&extra, &local()).unwrap_err();
    assert_eq!(refused["refused"][0]["file"], "notes.json");
    let climbing = vec![("report.json", br#"{"arms": "../../etc/shadow"}"#.to_vec())];
    assert!(build(&climbing, &local()).is_err());
    // A numeric secret is replaced by the redaction itself (the typed report has no such field to carry one).
    let copy = redacted(
        "report.json",
        br#"{"arms": [{"api_secret": 123456789}]}"#,
        &local(),
    )
    .unwrap();
    let value: serde_json::Value = serde_json::from_slice(&copy).unwrap();
    assert_eq!(value["arms"][0]["api_secret"], "<SECRET>");
}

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
    let files = super::super::super::build(&typed_report(), &json!({}));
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
    let files = vec![(
        "restore-proof.json",
        br#"{"basis": "x", "restoration_verified": true}"#.to_vec(),
    )];
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-8899aabbccddeeff", &files, &local()).unwrap();
    let path = root.path().join("export-8899aabbccddeeff");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();
    // A key outside the file's schema, with the sums rewritten to match: the hashes agree and the copy is still refused.
    let tampered = br#"{"basis": "x", "restoration_verified": true, "extra": 1}"#;
    std::fs::remove_file(path.join("restore-proof.json")).unwrap();
    std::fs::write(path.join("restore-proof.json"), tampered).unwrap();
    std::fs::remove_file(path.join(SUMS)).unwrap();
    std::fs::write(
        path.join(SUMS),
        format!(
            "{}  restore-proof.json\n",
            stutter_core::hash::sha256_hex(tampered)
        ),
    )
    .unwrap();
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
    let fine = [(
        "restore-proof.json",
        br#"{"basis": "x", "restoration_verified": true}"#.to_vec(),
    )];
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
}
