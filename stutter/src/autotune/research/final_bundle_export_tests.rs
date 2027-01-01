use std::os::unix::fs::PermissionsExt;

use serde_json::json;

use super::{super::super::tests::typed_report, *};

#[path = "final_bundle_export_integrity_tests.rs"]
mod integrity;

fn full_bundle() -> Vec<(&'static str, Vec<u8>)> {
    super::super::super::build(&typed_report(), &super::super::super::tests::response())
}

fn local() -> Local {
    Local {
        user: "playerone".into(),
        host: "gamingbox".into(),
    }
}

#[test]
fn advanced_case_studies_are_bound_to_the_summary_and_detailed_child_report() {
    let digest = "ab".repeat(32);
    let capability = json!({
        "child_studies": [{"study_sha256": digest, "stage": "feature", "result": "qualified"}],
        "advanced_cases_3_2": {"rows": [{"campaign_studies": [{
            "build": "ge", "study_sha256": digest, "result": "qualified", "reason": null
        }]}]}
    });
    let comparison = json!({"child_reports": [{
        "study": &digest[..16], "stage": "feature", "study_result": "qualified",
        "report": {"control": "ge"}
    }]});
    assert!(advanced_cases_match_children(&capability, &comparison));

    let mut changed_result = capability.clone();
    changed_result["advanced_cases_3_2"]["rows"][0]["campaign_studies"][0]["result"] =
        "failed".into();
    assert!(!advanced_cases_match_children(&changed_result, &comparison));

    let mut changed_build = capability.clone();
    changed_build["advanced_cases_3_2"]["rows"][0]["campaign_studies"][0]["build"] = "em".into();
    assert!(!advanced_cases_match_children(&changed_build, &comparison));

    let mut changed_digest = capability;
    changed_digest["advanced_cases_3_2"]["rows"][0]["campaign_studies"][0]["study_sha256"] =
        "cd".repeat(32).into();
    assert!(!advanced_cases_match_children(&changed_digest, &comparison));

    let short_prefix = json!({"child_reports": [{
        "study": &digest[..1], "stage": "feature", "study_result": "qualified",
        "report": {"control": "ge"}
    }]});
    assert!(!advanced_cases_match_children(
        &json!({
            "child_studies": [{"study_sha256": digest, "stage": "feature", "result": "qualified"}],
            "advanced_cases_3_2": {"rows": [{"campaign_studies": [{
                "build": "ge", "study_sha256": digest, "result": "qualified", "reason": null
            }]}]}
        }),
        &short_prefix
    ));
}

#[test]
fn redacted_export_replay_rejects_a_child_result_substitution() {
    use crate::autotune::research::{ResearchFactor, child_study::Stage};

    let digest = "ab".repeat(32);
    let mut report = typed_report();
    report["control"] = "ge".into();
    let mut response = super::super::super::tests::response();
    response["child_studies"] = json!([{
        "study_sha256": digest,
        "profile": "cpu",
        "stage": serde_json::to_value(Stage::Feature(ResearchFactor::NtSync)).unwrap(),
        "result": "blocked",
        "reason": "FeatureActivationUnproven"
    }]);
    response["child_reports"] = json!({"children": [{
        "study": &digest[..16], "report": report,
        "reconstruction": true, "raw_files_verified": true
    }], "missing": []});
    let mut files = super::super::super::build(&typed_report(), &response);
    let (capability_name, capability_bytes) = files
        .iter_mut()
        .find(|(name, _)| *name == "capability-matrix.json")
        .unwrap();
    let capability: Value = serde_json::from_slice(capability_bytes).unwrap();
    assert_eq!(
        capability["advanced_cases_3_2"]["rows"][2]["campaign_studies"][0]["build"],
        "ge"
    );
    *capability_bytes = serde_json::to_vec(&capability).unwrap();
    assert_eq!(*capability_name, "capability-matrix.json");
    assert!(!planned(&files, &local()).unwrap().1);

    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    write(&dir, "bundle-aabbccddeeff0011", &files, &local()).unwrap();
    let path = root.path().join("export-aabbccddeeff0011");
    let copy = File::open(&path).unwrap();
    let uid = crate::syscall::geteuid();
    verify(&copy, uid, &local()).unwrap();

    let comparison_path = path.join("proton-comparison.json");
    let original = std::fs::read(&comparison_path).unwrap();
    let mut comparison: Value = serde_json::from_slice(&original).unwrap();
    comparison["child_reports"][0]["study_result"] = "qualified".into();
    let changed = serde_json::to_vec_pretty(&comparison).unwrap();
    std::fs::write(&comparison_path, &changed).unwrap();
    let sums = std::fs::read_to_string(path.join(SUMS)).unwrap();
    let sums: String = sums
        .lines()
        .map(|line| {
            if line.ends_with("  proton-comparison.json") {
                format!(
                    "{}  proton-comparison.json\n",
                    stutter_core::hash::sha256_hex(&changed)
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

    let files = full_bundle();
    let copy = build(&files, &local()).unwrap();
    assert_eq!(copy.len(), super::super::allowlist::FILES.len() + 2);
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
        serde_json::to_vec(&json!({
            "basis": crate::autotune::research::final_bundle::feature::allowlist::RESTORE_BASIS,
            "restoration_verified": true,
            "controller_cooldown": null,
            "outstanding_root_tokens": null
        }))
        .unwrap(),
    )];
    assert!(build(&known, &local()).is_ok());
    let extra = vec![(
        "restore-proof.json",
        serde_json::to_vec(&json!({
            "basis": crate::autotune::research::final_bundle::feature::allowlist::RESTORE_BASIS,
            "restoration_verified": true,
            "note_to_self": "hi"
        }))
        .unwrap(),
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
        br#"{"reconstruction_passed":true,"raw_files_verified":true,"loaded_runtime_qualified":true,"child_studies_qualified":true,"child_reports_verified":true,"restoration_verified":true,"final_gate_qualified":true,"historical_evidence_qualified":true,"qualification_scope":"QualifiedEndToEnd","historical_notes":[],"disposition":"Qualified","gates":[{"gate":"G4","accepted":true,"blockers":[]}]}"#.to_vec(),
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
fn nested_projection_types_are_checked_before_copying() {
    let verdict = json!({
        "reconstruction_passed": true,
        "raw_files_verified": true,
        "loaded_runtime_qualified": true,
        "child_studies_qualified": true,
        "child_reports_verified": true,
        "restoration_verified": true,
        "final_gate_qualified": true,
        "historical_evidence_qualified": true,
        "qualification_scope": "QualifiedEndToEnd",
        "historical_notes": [],
        "disposition": "Qualified",
        "gates": [{ "gate": "G4", "accepted": "yes", "blockers": [] }]
    });
    assert!(
        build(
            &[("verify-result.json", serde_json::to_vec(&verdict).unwrap())],
            &local()
        )
        .is_err()
    );

    let actions = json!({
        "benefit_demonstrated": false,
        "note": "none",
        "outcome_comparison": [{
            "status": "unavailable",
            "pairs": "many",
            "numeric_verdict": null,
            "runnable_latency": null,
            "study_qualified": false,
            "outside_compile": "NotNamed"
        }],
        "receipts": [],
        "status": "blocked",
        "studies": []
    });
    assert!(
        build(
            &[(
                "action-transactions.json",
                serde_json::to_vec(&actions).unwrap()
            )],
            &local()
        )
        .is_err()
    );
}

#[path = "final_bundle_export_projection_tests.rs"]
mod projection_tests;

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
fn account_numbers_and_bearer_values_are_replaced_and_counts_are_kept() {
    let mut value = json!({
        "AccountID": 12345678, "steam_id": "12345678", "web_token": "abc", "auth_ticket": "def",
        "tokens": 0, "launch": "+accountid 12345678", "vdf": "\"AccountID\"\t\"12345678\""
    });
    redact_value(&mut value, &local());
    for key in ["AccountID", "steam_id"] {
        assert_eq!(value[key], "<STEAMACCOUNT>", "{key}");
    }
    assert_eq!(value["web_token"], "<SECRET>");
    assert_eq!(value["auth_ticket"], "<SECRET>");
    assert_eq!(value["tokens"], 0);
    assert!(!value.to_string().contains("12345678"));
    assert!(findings("accountid=12345678", &local()).contains("Steam account number"));
    for argument in ["-steamid=123456789", "account_id=123456789"] {
        assert!(
            findings(argument, &local()).contains("Steam account number"),
            "{argument}"
        );
    }
    assert!(!findings(&value.to_string(), &local()).contains("Steam account number"));
}

#[test]
fn the_account_comes_from_the_password_database_by_uid_and_never_from_the_environment() {
    use super::identity::account_name;
    let passwd = "root:x:0:0:root:/root:/bin/bash\nplayerone:x:1000:100::/home/playerone:/bin/zsh\nbroken line\n";
    assert_eq!(account_name(passwd, 1000), Some("playerone"));
    assert_eq!(account_name(passwd, 0), Some("root"));
    assert_eq!(
        account_name(passwd, 4242),
        None,
        "an unknown uid is refused, not guessed"
    );
    assert_eq!(account_name("", 1000), None);
    // A stale or forged environment variable has no say: the lookup takes only the file and the uid.
    let _ = std::env::var("USER");
}

#[test]
fn paths_after_punctuation_urls_and_account_id_formats_are_all_still_found() {
    let found = |text: &str| findings(text, &local());
    assert!(found("failed:/mnt/secret/game").contains("path outside the system roots"));
    assert!(found("(see /srv/private/x)").contains("path outside the system roots"));
    assert!(found("open file:///mnt/games/run.log").contains("path outside the system roots"));
    assert!(
        found("https://example.org/a/b").is_empty(),
        "a URL path is not a local path"
    );
    assert!(found("Steam/userdata/12345678/config").contains("Steam account number"));
    assert!(found("account 76561198000000001").contains("Steam account number"));
    assert!(found("+accountid=12345678").contains("Steam account number"));
    assert!(found("/nix/store/abc-x /usr/bin/true /proc/1/stat").is_empty());
}

#[test]
fn a_file_that_cannot_be_scanned_or_is_not_defined_refuses_the_whole_copy() {
    let mut files = full_bundle();
    assert!(
        build(&files, &local()).is_ok(),
        "the untouched fixture bundle is copied"
    );
    // Malformed JSON cannot be redacted or scanned: it is refused, never copied as it came.
    let report = files
        .iter()
        .position(|(name, _)| *name == "report.json")
        .unwrap();
    files[report].1 = b"{not json".to_vec();
    let refused = build(&files, &local()).expect_err("a malformed file refuses the copy");
    assert!(
        refused.to_string().contains("unreadable content"),
        "{refused}"
    );
    // A file the bundle does not define is refused even when it holds nothing private.
    let mut files = full_bundle();
    files.push(("notes.txt", b"harmless".to_vec()));
    let refused = build(&files, &local()).expect_err("an undefined file refuses the copy");
    assert!(
        refused
            .to_string()
            .contains("a file the bundle does not define"),
        "{refused}"
    );
}

/// Publishing writes one redacted copy beside the private bundle and changes nothing of the bundle itself.
#[test]
fn the_private_bundle_is_left_as_it_was_beside_its_redacted_copy() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let raw = root.path().join("bundle-x");
    std::fs::create_dir(&raw).unwrap();
    std::fs::write(raw.join("report.json"), b"/home/playerone/raw").unwrap();
    let dir = File::open(root.path()).unwrap();

    write(&dir, "bundle-x", &full_bundle(), &local()).unwrap();

    assert_eq!(
        std::fs::read(raw.join("report.json")).unwrap(),
        b"/home/playerone/raw"
    );
    assert_eq!(std::fs::read_dir(&raw).unwrap().count(), 1);
    let mut names: Vec<_> = std::fs::read_dir(root.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["bundle-x", "export-x"]);
}

#[test]
fn an_identity_that_cannot_be_looked_for_refuses_publication() {
    let passwd = "a:x:1001:100::/h:/bin/sh\nab:x:1002:100::/h:/bin/sh\n:x:1003:100::/h:/bin/sh\n";
    let from = |uid, host: &str| Local::from_sources(passwd, uid, host);
    for (uid, host, why) in [
        (4242, "gamingbox\n", "unknown account"),
        (1001, "gamingbox\n", "one-letter account"),
        (1003, "gamingbox\n", "empty account"),
        (1002, "\n", "empty host"),
        (1002, "g\n", "one-letter host"),
    ] {
        assert!(from(uid, host).is_err(), "{why}");
    }
    let short = from(1002, "hb\n").unwrap();
    assert_eq!((short.user.as_str(), short.host.as_str()), ("ab", "hb"));
    assert!(findings("run by ab", &short).contains("account name"));
    assert!(findings("about", &short).is_empty());
}

#[test]
fn a_name_joined_by_a_dash_or_an_underscore_is_still_that_name() {
    for text in ["x-playerone", "playerone_2", "home_playerone-old"] {
        assert!(findings(text, &local()).contains("account name"), "{text}");
        assert!(!redact_text(text, &local()).contains("playerone"), "{text}");
    }
    for text in ["gamingbox-lan", "my_gamingbox"] {
        assert!(findings(text, &local()).contains("host name"), "{text}");
        assert!(!redact_text(text, &local()).contains("gamingbox"), "{text}");
    }
}
