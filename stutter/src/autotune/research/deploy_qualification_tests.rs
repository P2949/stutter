use std::os::unix::fs::symlink;

use super::*;

fn unit(name: &str, exec: &str) -> UnitReceipt {
    UnitReceipt {
        undeclared_drop_ins: Vec::new(),
        unit: name.to_owned(),
        active_state: "active".to_owned(),
        exec_path: exec.to_owned(),
        binary_sha256: "b".repeat(64),
        main_pid: 1,
        running_binary_sha256: Some("b".repeat(64)),
        running_argv0: None,
        start_ticks: Some(1),
    }
}

fn complete() -> (DeployReceipt, DeployReview) {
    let own = "b".repeat(64);
    let mut receipt = super::super::deploy_receipt::receipt(Vec::new(), &own, 1_000, None);
    receipt.smoke = Some(SmokeEvidence {
        result_sha256: "1".repeat(64),
        suite: SMOKE_SUITE.to_owned(),
        evidence_kind: "controlled_real".to_owned(),
        status: "PASS".to_owned(),
        binary_sha256: own,
        finished_unix: 900,
        steam_tool_registered: true,
        cases_clean: true,
        toplevel: Some("/nix/store/new".to_owned()),
    });
    receipt.toplevel = Some("/nix/store/new".to_owned());
    receipt.retained_toplevels = vec!["/nix/store/new".to_owned(), "/nix/store/old".to_owned()];
    let review = DeployReview {
        reviewed_unix: 950,
        toplevel: "/nix/store/new".to_owned(),
        nix_validation_receipt_sha256: "2".repeat(64),
        nix_validation_exit_status: 0,
        activation_scope_accepted: true,
        rollback_toplevel: "/nix/store/old".to_owned(),
    };
    (receipt, review)
}

/// A52-04: what the earlier judgement let through.
#[test]
fn a_partial_stale_or_foreign_smoke_and_an_unapproved_rollback_do_not_qualify() {
    let own = "b".repeat(64);
    let (receipt, review) = complete();
    let judged = |change: &dyn Fn(&mut DeployReceipt, &mut DeployReview)| {
        let (mut receipt, mut review) = (receipt.clone(), review.clone());
        change(&mut receipt, &mut review);
        missing(&receipt, Some(&review), &own)
    };
    assert_eq!(
        judged(&|r, _| r.smoke.as_mut().unwrap().cases_clean = false),
        ["ProductionSmokeNotPassed"]
    );
    assert_eq!(
        judged(&|r, _| r.captured_unix = 900 + MAX_SMOKE_AGE_SECONDS + 1),
        ["ProductionSmokeStale"]
    );
    for other in [None, Some("/nix/store/older".to_owned())] {
        assert_eq!(
            judged(&|r, _| r.smoke.as_mut().unwrap().toplevel = other.clone()),
            ["ProductionSmokeOfAnotherSystem"]
        );
    }
    // Not retained, the running system itself, and nothing named.
    for closure in ["/nix/store/gone", "/nix/store/new", ""] {
        assert_eq!(
            judged(&|_, review| review.rollback_toplevel = closure.to_owned()),
            ["RollbackGenerationNotRetained"],
            "{closure}"
        );
    }
    assert_eq!(
        judged(&|_, review| review.nix_validation_receipt_sha256 = "Z".repeat(64)),
        ["DeploymentReviewRefused"]
    );
}

#[test]
fn only_a_whole_passing_run_with_unique_cases_is_clean() {
    let case = |name: &str, status: &str| serde_json::json!({ "name": name, "status": status });
    let run = |extra: Vec<Value>, blocked: Vec<&str>| {
        let mut cases: Vec<Value> = REQUIRED_CASES.map(|name| case(name, "PASS")).to_vec();
        cases.extend(extra);
        cases_clean(&serde_json::json!({ "cases": cases, "blocked_by": blocked }))
    };
    // A run cut short is not whole, however well what it names went.
    assert!(!cases_clean(
        &serde_json::json!({ "cases": [case("a", "PASS")] })
    ));
    assert!(run(vec![], vec![]));
    assert!(run(vec![case("a", "PASS"), case("b", "PASS")], vec![]));
    assert!(!run(vec![case("a", "PASS"), case("b", "FAIL")], vec![]));
    assert!(!run(vec![case("a", "PASS"), case("a", "PASS")], vec![]));
    assert!(!run(vec![case("a", "PASS")], vec!["busy host"]));
    assert!(starts(
        "[Service]\nExecStart=-/nix/store/x/bin/stutter daemon\n",
        "/nix/store/x/bin/stutter"
    ));
    assert!(!starts(
        "Environment=OLD=/nix/store/x/bin/stutter\nExecStart=/bin/true\n",
        "/nix/store/x/bin/stutter"
    ));
}

#[test]
fn identity_alone_qualifies_nothing_and_each_missing_part_is_named() {
    let (mut receipt, review) = complete();
    let mut dropped = unit("stutter.service", "/nix/store/x/bin/stutter");
    dropped
        .undeclared_drop_ins
        .push("/run/systemd/system/x.service.d/override.conf".into());
    receipt.units.push(dropped);
    assert_eq!(
        missing(&receipt, Some(&review), &"b".repeat(64)),
        ["UnitDropInNotDeclared"]
    );
    let (receipt, mut review) = complete();
    review.reviewed_unix = 0;
    let mut late = receipt;
    late.captured_unix = MAX_SMOKE_AGE_SECONDS + 1;
    assert!(missing(&late, Some(&review), &"b".repeat(64)).contains(&"DeploymentReviewStale"));
    let own = "b".repeat(64);
    let (receipt, review) = complete();
    assert!(missing(&receipt, Some(&review), &own).is_empty());

    let mut bare = receipt.clone();
    (bare.smoke, bare.toplevel, bare.rollback_toplevel) = (None, None, None);
    bare.retained_toplevels.clear();
    assert_eq!(
        missing(&bare, None, &own),
        [
            "ProductionSmokeMissing",
            "SystemClosureNotBound",
            "RollbackGenerationNotRetained",
            "NixValidationAndActivationNotReviewed",
        ]
    );
    let smoke = |change: &dyn Fn(&mut SmokeEvidence)| {
        let mut receipt = receipt.clone();
        change(receipt.smoke.as_mut().unwrap());
        missing(&receipt, Some(&review), &own)
    };
    assert_eq!(
        smoke(&|s| s.binary_sha256 = "c".repeat(64)),
        ["ProductionSmokeOfAnotherBuild"]
    );
    for broken in [
        smoke(&|s| s.status = "BlockedResource".to_owned()),
        smoke(&|s| s.status = "FAIL".to_owned()),
        smoke(&|s| s.evidence_kind = "fixture".to_owned()),
        smoke(&|s| s.suite = "other".to_owned()),
        smoke(&|s| s.finished_unix = 2_000),
    ] {
        assert_eq!(broken, ["ProductionSmokeNotPassed"]);
    }
    assert_eq!(
        smoke(&|s| s.steam_tool_registered = false),
        ["SteamToolNotRegistered"]
    );
    let reviewed = |change: &dyn Fn(&mut DeployReview)| {
        let mut review = review.clone();
        change(&mut review);
        missing(&receipt, Some(&review), &own)
    };
    assert_eq!(
        reviewed(&|r| r.toplevel = "/nix/store/other".to_owned()),
        ["DeploymentReviewOfAnotherSystem"]
    );
    assert_eq!(
        reviewed(&|r| r.activation_scope_accepted = false),
        ["DeploymentReviewRefused"]
    );
    assert_eq!(
        reviewed(&|r| r.nix_validation_exit_status = 1),
        ["DeploymentReviewRefused"]
    );
}

#[test]
fn an_uninspected_deployment_is_blocked_and_identity_stays_its_own_fact() {
    assert_eq!(
        Deployment::default().blockers(),
        [
            "DeploymentNotAttested",
            "DeploymentQualificationNotInspected"
        ]
    );
    let identified = Deployment {
        identity: true,
        missing: Some(vec!["ProductionSmokeMissing"]),
    };
    assert_eq!(identified.blockers(), ["ProductionSmokeMissing"]);
}

#[test]
fn the_closure_is_bound_through_its_own_unit_files_and_the_earlier_generation_must_resolve() {
    let root = tempfile::tempdir().unwrap();
    let system = root.path().join("system");
    std::fs::create_dir_all(system.join("etc/systemd/system")).unwrap();
    std::fs::write(
        system.join("etc/systemd/system/stutter-x@.service"),
        "[Service]\nExecStart=/nix/store/bin autotune\n",
    )
    .unwrap();
    let bound = |exec| bound_toplevel(&system, &[unit("stutter-x@u.service", exec)]);
    assert!(bound("/nix/store/bin").is_some());
    assert!(bound("/nix/store/other").is_none());
    assert!(bound_toplevel(&system, &[]).is_none());

    let profiles = root.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    symlink("system-7-link", profiles.join("system")).unwrap();
    assert!(previous_generation(&profiles).is_none());
    symlink(&system, profiles.join("system-6-link")).unwrap();
    assert!(previous_generation(&profiles).is_some());
}

#[test]
fn a_smoke_result_is_read_with_the_digest_of_what_was_read() {
    let dir = tempfile::tempdir().unwrap();
    assert!(read_smoke(dir.path()).is_err());
    std::fs::write(
        dir.path().join("result.json"),
        r#"{"suite":"live_packaged_service_smoke","evidence_kind":"controlled_real","status":"PASS",
            "finished_unix_ms":5000,"provenance":{"build_under_test_sha256":"abc"}}"#,
    )
    .unwrap();
    let smoke = read_smoke(dir.path()).unwrap();
    assert_eq!(
        (
            smoke.status.as_str(),
            smoke.binary_sha256.as_str(),
            smoke.finished_unix
        ),
        ("PASS", "abc", 5)
    );
    assert_eq!(smoke.result_sha256.len(), 64);
}

#[test]
fn a_smoke_that_passed_with_no_dispatcher_registered_is_read_as_unregistered() {
    let read = |detail: &str, status: &str| {
        let directory = tempfile::tempdir().unwrap();
        let result = serde_json::json!({"status": "PASS", "cases": [{
            "name": "steam_registered_dispatcher_runs_the_pinned_build", "status": status, "detail": detail,
        }]});
        std::fs::write(directory.path().join("result.json"), result.to_string()).unwrap();
        read_smoke(directory.path()).unwrap().steam_tool_registered
    };
    assert!(read(
        "Steam's tool runs /nix/store/x with SHA-256 aa",
        "PASS"
    ));
    assert!(!read(
        "no research dispatcher is registered with Steam",
        "PASS"
    ));
    assert!(!read(
        "Steam's tool runs /nix/store/x with SHA-256 aa",
        "FAIL"
    ));
}
