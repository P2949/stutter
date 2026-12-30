use std::fs;

use super::*;

pub(crate) struct Dir(pub(crate) std::path::PathBuf);
static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl Dir {
    pub(crate) fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "stutter-evidence-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    pub(crate) fn join(&self, name: &str) -> std::path::PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const DIGEST: &str = "89abcdef0123456789abcdef0123456789abcdef0123456789abcdef01234567";

pub(crate) fn environment(suite: &str) -> Value {
    json!({"schema_version":1,"suite":suite,"evidence_kind":"controlled_real",
        "capture_id":format!("{suite}-0123456-1000"),"captured_unix_ms":1000,"commit":COMMIT,
        "source_dirty":false,"source_matches_binary":true,"source_matches_harness":true,
        "binary_version":"stutter 0.1.0 (git 0123456)","binary_sha256":DIGEST,"harness_sha256":DIGEST,
        "cargo_lock_sha256":DIGEST,"kernel_release":"6.18.55","distribution":"ID=testos",
        "cpu_model":"Test CPU","cpu_online":"0-3","rust":"rustc 1.0",
        "proc_version":"Linux version 6.18.55 (builder@buildhost)",
        "artifact_schema":{"evidence_result":1},"gpu_relevant":false})
}

/// A raw suite directory whose logs deliberately contain local identity.
pub(crate) fn raw(suite: &str, leak: &str) -> Dir {
    let raw = Dir::new("raw");
    fs::write(
        raw.join("environment.json"),
        serde_json::to_vec_pretty(&environment(suite)).unwrap(),
    )
    .unwrap();
    fs::write(
        raw.join("result.json"),
        serde_json::to_vec_pretty(
            &json!({"schema_version":1,"suite":suite,"evidence_kind":"controlled_real",
            "status":"PASS","capture_id":format!("{suite}-0123456-1000"),"captured_unix_ms":1000,
            "finished_unix_ms":2000,"scope":"unit test","error":null,
            "cases":cases_for(suite),"not_claimed":["everything else"]}),
        )
        .unwrap(),
    )
    .unwrap();
    fs::create_dir(raw.join("one")).unwrap();
    fs::write(
        raw.join("one/controller.stderr"),
        format!("started {leak}\n"),
    )
    .unwrap();
    fs::write(raw.join("one/before.json"), "[{\"mask\":\"0-3\"}]").unwrap();
    raw
}

fn local_leak() -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/home/tester".to_owned());
    format!("home={home}/.local/state cwd=/tmp/scratch-xyz")
}

pub(crate) fn export(raw: &Dir, out: &Dir) -> anyhow::Result<std::path::PathBuf> {
    let bundle = out.join("bundle");
    export_bundle(Path::new("/nonexistent/checkout"), &raw.0, &bundle)?;
    Ok(bundle)
}

pub(crate) fn rewrite_manifest(bundle: &Path) {
    let mut manifest = String::new();
    for relative in verify::list_files(bundle).unwrap() {
        if relative != "MANIFEST.sha256" {
            manifest.push_str(&manifest_line(
                &sha256::sha256_hex(&fs::read(bundle.join(&relative)).unwrap()),
                &relative,
            ));
        }
    }
    fs::write(bundle.join("MANIFEST.sha256"), manifest).unwrap();
}

#[test]
fn export_sanitizes_and_the_independent_verifier_accepts_every_suite() {
    for suite in KNOWN_SUITES {
        let (raw, out) = (raw(suite, &local_leak()), Dir::new("out"));
        let bundle = export(&raw, &out).unwrap();
        verify_bundle(&bundle).unwrap();
        let log = fs::read_to_string(bundle.join("logs/one/controller.stderr")).unwrap();
        assert!(log.contains("<TMP>/scratch-xyz"), "{log}");
        assert!(!log.contains("/tmp/"));
        let environment = read_json(&bundle.join("environment.json")).unwrap();
        assert!(environment.get("proc_version").is_none());
        assert_eq!(environment["distribution"], "ID=testos");
        assert!(bundle.join("artifacts/result.json").is_file());
        assert!(bundle.join("README.md").is_file());
    }
}

#[test]
fn verifier_rejects_tampering_missing_files_and_stale_manifests() {
    let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let bundle = export(&raw, &out).unwrap();
    verify_bundle(&bundle).unwrap();
    fs::write(bundle.join("artifacts/one/before.json"), "[]").unwrap();
    assert!(verify_bundle(&bundle).is_err(), "digest mismatch");
    rewrite_manifest(&bundle);
    verify_bundle(&bundle).unwrap();
    fs::remove_file(bundle.join("validation.json")).unwrap();
    assert!(verify_bundle(&bundle).is_err(), "required file");
}

#[test]
fn verifier_reads_nothing_through_a_link_or_past_the_size_limit() {
    let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let bundle = export(&raw, &out).unwrap();
    let artifact = bundle.join("artifacts/one/before.json");
    let elsewhere = out.join("elsewhere.json");
    fs::rename(&artifact, &elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &artifact).unwrap();
    assert!(verify_bundle(&bundle).is_err(), "linked artifact");

    fs::remove_file(&artifact).unwrap();
    fs::rename(&elsewhere, &artifact).unwrap();
    verify_bundle(&bundle).unwrap();
    fs::File::create(bundle.join("MANIFEST.sha256"))
        .unwrap()
        .set_len(MAX_FILE_BYTES + 1)
        .unwrap();
    assert!(verify_bundle(&bundle).is_err(), "oversized manifest");
}

#[test]
fn verifier_is_fail_closed_on_privacy_even_with_a_valid_manifest() {
    for leak in [
        "path /home/someone/project",
        "scratch /tmp/x",
        "mail a.b@example.org",
        "password=hunter2",
        "SSH_AUTH_SOCK=/run/user/1000/ssh",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
    ] {
        let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
        let bundle = export(&raw, &out).unwrap();
        fs::write(bundle.join("logs/one/controller.stderr"), leak).unwrap();
        rewrite_manifest(&bundle);
        let error = format!("{:#}", verify_bundle(&bundle).unwrap_err());
        assert!(error.contains("privacy_scan"), "{leak}: {error}");
    }
}

#[test]
fn verifier_rejects_inconsistent_receipts() {
    let mutate = |change: &dyn Fn(&mut Value)| {
        let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
        let bundle = export(&raw, &out).unwrap();
        let mut receipt = read_json(&bundle.join("receipt.json")).unwrap();
        change(&mut receipt);
        fs::write(
            bundle.join("receipt.json"),
            serde_json::to_vec_pretty(&receipt).unwrap(),
        )
        .unwrap();
        rewrite_manifest(&bundle);
        verify_bundle(&bundle).is_err()
    };
    assert!(!mutate(&|_| {}), "control must verify");
    assert!(mutate(&|r| r["suite"] = json!("live_affinity")), "suite");
    assert!(
        mutate(&|r| r["evidence_kind"] = json!("real_workload")),
        "kind"
    );
    assert!(
        mutate(&|r| r["evidence_kind"] = json!("guess")),
        "unknown kind"
    );
    assert!(mutate(&|r| r["status"] = json!("MAYBE")), "status");
    assert!(
        mutate(&|r| r["source"]["dirty"] = json!(true)),
        "dirty PASS"
    );
    assert!(mutate(&|r| r["not_claimed"] = json!([])), "limitations");
    assert!(
        mutate(&|r| r["environment"] = json!("/etc/passwd")),
        "absolute reference"
    );
    assert!(
        mutate(&|r| r["environment"] = json!("../environment.json")),
        "escaping reference"
    );
    assert!(
        mutate(&|r| r["cases"][0]["status"] = json!("FAIL")),
        "PASS with failing case"
    );
    assert!(mutate(&|r| r["source"]["commit"] = json!("zz")), "commit");
}

#[test]
fn verifier_rejects_unexpected_and_raw_artifacts() {
    for (name, bytes) in [
        ("artifacts/blob.bin", b"text".to_vec()),
        ("artifacts/id_rsa", b"text".to_vec()),
        ("artifacts/raw.dat", vec![0, 159, 146, 150]),
        ("stray.txt", b"text".to_vec()),
        ("other/file.json", b"{}".to_vec()),
    ] {
        let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
        let bundle = export(&raw, &out).unwrap();
        fs::create_dir_all(bundle.join(name).parent().unwrap()).unwrap();
        fs::write(bundle.join(name), bytes).unwrap();
        rewrite_manifest(&bundle);
        assert!(verify_bundle(&bundle).is_err(), "{name}");
    }
    let (raw, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let bundle = export(&raw, &out).unwrap();
    std::os::unix::fs::symlink("/etc/hostname", bundle.join("artifacts/link")).unwrap();
    assert!(verify_bundle(&bundle).is_err(), "symlink");
}

#[test]
fn export_refuses_incomplete_provenance_and_unsafe_inputs_without_publishing() {
    // Historical evidence without capture identity must be rerun, not repaired.
    let (raw_dir, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let mut environment = environment("live_recovery");
    environment.as_object_mut().unwrap().remove("capture_id");
    fs::write(
        raw_dir.join("environment.json"),
        serde_json::to_vec(&environment).unwrap(),
    )
    .unwrap();
    let error = format!("{:#}", export(&raw_dir, &out).unwrap_err());
    assert!(error.contains("rerun"), "{error}");
    assert!(!out.join("bundle").exists() && !out.join("bundle.partial").exists());

    for (name, bytes) in [("core", vec![0_u8, 1, 2]), ("secret.key", b"x".to_vec())] {
        let (raw_dir, out) = (raw("live_recovery", "ok"), Dir::new("out"));
        fs::write(raw_dir.join(name), bytes).unwrap();
        assert!(export(&raw_dir, &out).is_err(), "{name}");
        assert!(!out.join("bundle").exists() && !out.join("bundle.partial").exists());
    }
    // A credential that survives sanitization blocks publication.
    let (raw_dir, out) = (raw("live_recovery", "password=hunter2"), Dir::new("out"));
    assert!(export(&raw_dir, &out).is_err());
    assert!(!out.join("bundle").exists());
}

#[test]
fn evidence_kinds_round_trip_and_unknown_is_rejected() {
    for kind in EvidenceKind::ALL {
        assert_eq!(EvidenceKind::parse(kind.as_str()).unwrap(), kind);
    }
    assert!(EvidenceKind::parse("real").is_err());
}

#[test]
fn real_workload_overhead_bundles_export_and_verify_with_their_own_kind() {
    let (raw_dir, out) = (raw("live_overhead", "ok"), Dir::new("out"));
    for file in ["environment.json", "result.json"] {
        let path = raw_dir.join(file);
        let mut value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        value["evidence_kind"] = json!("real_workload");
        fs::write(&path, serde_json::to_vec_pretty(&value).unwrap()).unwrap();
    }
    let bundle = export(&raw_dir, &out).unwrap();
    verify_bundle(&bundle).unwrap();
    let receipt = read_json(&bundle.join("receipt.json")).unwrap();
    assert_eq!(receipt["evidence_kind"], "real_workload");
    assert_eq!(receipt["suite"], "live_overhead");
    // The controlled and real-workload runs are told apart by kind, not by suite id.
    let entry = crate::evidence_bundle::verified_index_entry(&bundle).unwrap();
    assert_eq!(entry["evidence_kind"], "real_workload");
}

#[test]
fn real_recordings_with_line_delimited_streams_export_and_the_installed_workload_is_not_evidence() {
    let raw = raw("live_observation", "nothing");
    fs::write(raw.join("one/interval.json"), "{\"a\":1}\n{\"a\":2}\n").unwrap();
    fs::create_dir_all(raw.join("steamapps/common/Game")).unwrap();
    // A case that installs its own fixture under a per-case directory is excluded the same way.
    fs::create_dir_all(raw.join("case/steamapps/common/Other")).unwrap();
    fs::write(
        raw.join("case/steamapps/common/Other/Other"),
        vec![0_u8; (MAX_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    // Far above the size limit and not text: exporting it would fail the whole bundle.
    fs::write(
        raw.join("steamapps/common/Game/Game"),
        vec![0_u8; (MAX_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    let out = Dir::new("out");
    let bundle = export(&raw, &out).unwrap();
    verify_bundle(&bundle).unwrap();
    assert!(bundle.join("artifacts/one/interval.json").is_file());
    assert!(!bundle.join("artifacts/steamapps").exists());
    assert!(!bundle.join("artifacts/case/steamapps").exists());
    // A genuinely broken stream is still rejected.
    fs::write(
        bundle.join("artifacts/one/interval.json"),
        "{\"a\":1}\n{broken\n",
    )
    .unwrap();
    rewrite_manifest(&bundle);
    assert!(verify_bundle(&bundle).is_err());
}

fn leftover_staging(out: &Dir) -> Vec<String> {
    fs::read_dir(&out.0)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".partial"))
        .collect()
}

#[test]
fn a_pre_existing_partial_directory_is_never_adopted_or_removed() {
    let (raw_dir, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let unrelated = out.join("bundle.partial");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("sentinel"), "keep me").unwrap();
    // Both on success and on a refusal, an unrelated directory of that name stays exactly as it was.
    let bundle = export(&raw_dir, &out).unwrap();
    verify_bundle(&bundle).unwrap();
    assert_eq!(
        fs::read_to_string(unrelated.join("sentinel")).unwrap(),
        "keep me"
    );
    let (raw_dir, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let unrelated = out.join("bundle.partial");
    fs::create_dir_all(&unrelated).unwrap();
    fs::write(unrelated.join("sentinel"), "keep me").unwrap();
    fs::write(raw_dir.join("secret.key"), b"x").unwrap();
    assert!(export(&raw_dir, &out).is_err());
    assert_eq!(
        fs::read_to_string(unrelated.join("sentinel")).unwrap(),
        "keep me"
    );
    assert_eq!(leftover_staging(&out), vec!["bundle.partial".to_owned()]);
}

#[test]
fn an_oversized_or_non_regular_input_is_refused_before_it_is_read() {
    let (raw_dir, out) = (raw("live_recovery", "ok"), Dir::new("out"));
    let huge = fs::File::create(raw_dir.join("huge.log")).unwrap();
    huge.set_len(MAX_FILE_BYTES + 1).unwrap();
    let error = format!("{:#}", export(&raw_dir, &out).unwrap_err());
    assert!(error.contains("size limit"), "{error}");
    assert!(
        leftover_staging(&out).is_empty(),
        "{:?}",
        leftover_staging(&out)
    );
    assert!(!out.join("bundle").exists());
}

/// A45-14: publication never replaces a destination that appeared while staging, even an empty directory.
#[test]
fn publication_does_not_replace_a_destination_that_appeared_meanwhile() {
    let root = std::env::temp_dir().join(format!("bundle-publish-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("staged")).unwrap();
    fs::write(root.join("staged/x"), "new").unwrap();
    fs::create_dir(root.join("out")).unwrap();
    assert!(super::export::publish_no_replace(&root.join("staged"), &root.join("out")).is_err());
    assert!(
        root.join("staged/x").exists(),
        "the staging is untouched by a refused publish"
    );
    fs::remove_dir(root.join("out")).unwrap();
    super::export::publish_no_replace(&root.join("staged"), &root.join("out")).unwrap();
    assert_eq!(fs::read_to_string(root.join("out/x")).unwrap(), "new");
    let _ = fs::remove_dir_all(&root);
}

fn cases_for(suite: &str) -> Vec<Value> {
    let mut cases = vec![json!({"checkpoint":"one","status":"PASS"})];
    if suite == crate::evidence_metadata::SUITE_PACKAGED_SERVICE_SMOKE {
        cases.extend(
            super::verify::HARDENED_SMOKE_CASES
                .iter()
                .map(|name| json!({"checkpoint":name,"status":"PASS"})),
        );
    }
    cases
}

#[test]
fn an_export_publishes_no_name_digest_and_no_identity_in_file_names() {
    let account = crate::sanitize_run::local_identity().unwrap().users[0].clone();
    let raw = raw(KNOWN_SUITES[0], &local_leak());
    fs::write(raw.join(&format!("{account}_notes.txt")), "text\n").unwrap();
    let out = Dir::new("out");
    let bundle = export(&raw, &out).unwrap();
    let receipt = fs::read_to_string(bundle.join("receipt.json")).unwrap();
    assert!(!receipt.contains("local_identity_sha256"));
    assert!(bundle.join("logs/<USER>_notes.txt").exists());
    for relative in verify::list_files(&bundle).unwrap() {
        assert!(!relative.contains(&account), "{relative}");
    }
    verify_bundle(&bundle).unwrap();
}

/// A52-04: a harness built at one commit may test a binary built at another, and then says so.
#[test]
fn the_binary_and_the_harness_each_name_their_own_commit() {
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    let with = |binary_commit: Option<&str>, version: &str| {
        let raw = raw("live_recovery", "ok");
        let mut environment = environment("live_recovery");
        if let Some(commit) = binary_commit {
            environment["binary_commit"] = json!(commit);
        }
        environment["binary_version"] = json!(version);
        fs::write(
            raw.join("environment.json"),
            serde_json::to_vec(&environment).unwrap(),
        )
        .unwrap();
        let out = Dir::new("out");
        export(&raw, &out).and_then(|bundle| verify_bundle(&bundle).map(drop))
    };
    let fedcba = "stutter 0.1.0 (git fedcba9)";
    with(Some(other), fedcba).unwrap();
    assert!(with(None, fedcba).is_err(), "unstated, so one commit");
    assert!(with(Some(COMMIT), fedcba).is_err(), "names another");
    assert!(with(Some("fedcba9"), fedcba).is_err(), "not a whole commit");
}

/// A52-04 review: a real capture of another build reports that the source does not match it, so the service
/// smoke of a deployed binary by a later harness could never be published as passed.
#[test]
fn a_service_smoke_of_another_named_build_can_pass_and_no_other_mismatch_can() {
    let other = "fedcba9876543210fedcba9876543210fedcba98";
    let passes = |suite: &str, binary_commit: Option<&str>| {
        let mut environment = environment(suite);
        environment["source_matches_binary"] = json!(false);
        if let Some(commit) = binary_commit {
            environment["binary_commit"] = json!(commit);
        }
        let receipt = json!({
            "suite": suite, "status": "PASS",
            "source": {"dirty": false, "matches_binary": false},
            "cases": crate::evidence_bundle::verify::HARDENED_SMOKE_CASES
                .iter()
                .map(|name| json!({"name": name, "status": "PASS"}))
                .collect::<Vec<_>>(),
        });
        crate::evidence_bundle::verify::check_status(&receipt, &environment).is_ok()
    };
    let smoke = crate::evidence_metadata::SUITE_PACKAGED_SERVICE_SMOKE;
    assert!(passes(smoke, Some(other)));
    assert!(!passes(smoke, None));
    assert!(!passes(smoke, Some(COMMIT)));
    assert!(!passes("live_recovery", Some(other)));
}
