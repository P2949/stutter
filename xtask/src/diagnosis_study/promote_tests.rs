//! Promotion and import are all-or-nothing and never overwrite or alias an existing file.
use std::{fs, os::unix::fs::MetadataExt};

use super::{
    promote::{copy_immutable, copy_tree, promote},
    store::{Role, RunRecord, StudyDir},
};
use crate::validation_campaign::scenarios::model::Family;

const FIXTURE: &str =
    include_str!("../../../stutter/tests/fixtures/runs/real_clean_vkmark_0af7e274/fixture.toml");

fn run() -> RunRecord {
    RunRecord {
        seq: 1,
        scenario: "v2-scheduler-control".into(),
        family: Some(Family::Scheduler),
        role: Role::Control,
        pair: 0,
        accepted: true,
        stage: None,
        reasons: vec![],
        capture_id: Some("sc-x".into()),
        fixture: Some("real_v2_x".into()),
        metrics: serde_json::json!({"primary": 1.0, "supporting": {}}),
        unix_ms: 0,
    }
}

fn study(dir: &crate::evidence_bundle::tests::Dir) -> StudyDir {
    StudyDir(dir.0.clone())
}

#[test]
fn a_promotion_that_fails_leaves_no_corpus_fixture_and_a_retry_cleans_the_leftover() {
    let guard = crate::evidence_bundle::tests::Dir::new("promote-fail");
    let study = study(&guard);
    let original = study.fixtures().join("real_v2_x");
    fs::create_dir_all(&original).expect("fixture dir");
    fs::write(original.join("interval.json"), "{}\n").expect("interval");
    // No fixture.toml: the copy succeeds but the annotation cannot be read.
    let error =
        promote(&study, "s", &run(), "g", &"b".repeat(64)).expect_err("missing fixture.toml");
    assert!(!format!("{error:#}").is_empty());
    let corpus = study.calibration().join("fixtures/real_v2_x");
    assert!(!corpus.exists(), "nothing half-promoted in the corpus");
    // A crash left a half-copied directory behind; the retry removes it and completes.
    fs::write(original.join("fixture.toml"), FIXTURE).expect("fixture.toml");
    fs::write(study.calibration().join("promoting/real_v2_x/stale"), "x").expect("stale");
    promote(&study, "s", &run(), "g", &"b".repeat(64)).expect("retry");
    assert!(corpus.join("fixture.toml").is_file());
    assert!(!corpus.join("stale").exists());
    assert!(!study.calibration().join("promoting/real_v2_x").exists());
}

#[test]
fn a_copy_never_overwrites_different_content_and_is_never_a_hard_link() {
    let guard = crate::evidence_bundle::tests::Dir::new("copy-immutable");
    let dir = guard.0.clone();
    let (from, to) = (dir.join("from"), dir.join("to"));
    fs::write(&from, "one").expect("from");
    copy_immutable(&from, &to).expect("copy");
    assert_ne!(
        fs::metadata(&from).expect("from").ino(),
        fs::metadata(&to).expect("to").ino(),
        "an independent file, not a hard-link alias"
    );
    copy_immutable(&from, &to).expect("identical existing content is accepted");
    fs::write(&to, "two").expect("diverge");
    let error = copy_immutable(&from, &to).expect_err("different content");
    assert!(error.to_string().contains("different content"), "{error}");
    assert_eq!(
        fs::read_to_string(&to).expect("to"),
        "two",
        "not overwritten"
    );

    let tree = dir.join("tree");
    fs::create_dir_all(&tree).expect("tree");
    std::os::unix::fs::symlink(&from, tree.join("link")).expect("symlink");
    assert!(
        copy_tree(&tree, &dir.join("out")).is_err(),
        "only regular files are copied"
    );
}

#[test]
fn a_family_whose_promotion_fails_returns_an_error_and_promotes_nothing_it_did_not_finish() {
    use super::driver::promote_family;
    let guard = crate::evidence_bundle::tests::Dir::new("promote-family");
    let study = study(&guard);
    let original = study.fixtures().join("real_v2_x");
    fs::create_dir_all(&original).expect("fixture dir");
    // The accepted capture has no fixture.toml: the family is an error, never a count to pass on.
    let result = promote_family(&study, "s", &[run()], Family::Scheduler, 1, &"b".repeat(64));
    assert!(result.is_err());
    assert!(!study.calibration().join("fixtures/real_v2_x").exists());
    // Mixed, rejected and out-of-range-pair runs are not promoted at all.
    let mut skipped = run();
    skipped.accepted = false;
    assert_eq!(
        promote_family(&study, "s", &[skipped], Family::Scheduler, 1, "d").expect("none"),
        0
    );
}

#[test]
fn a_pass_is_recorded_only_once_its_fixtures_are_in_the_corpus() {
    use super::{
        driver::record_decision,
        store::{Decision, Outcome},
    };
    let guard = crate::evidence_bundle::tests::Dir::new("promote-decision");
    let study = study(&guard);
    let original = study.fixtures().join("real_v2_x");
    fs::create_dir_all(&original).expect("fixture dir");
    let pass = Decision {
        family: Family::Scheduler,
        pairs: 1,
        outcome: Outcome::Pass,
        report_sha256: "b".repeat(64),
        unix_ms: 0,
    };
    // Promotion fails for want of fixture.toml, so no pass is on record and the family is evaluated again.
    assert!(record_decision(&study, "s", &[run()], &pass).is_err());
    assert!(study.decisions().expect("decisions").is_empty());
    fs::write(original.join("fixture.toml"), FIXTURE).expect("fixture.toml");
    record_decision(&study, "s", &[run()], &pass).expect("retry");
    assert_eq!(study.decisions().expect("decisions").len(), 1);
    assert!(
        study
            .calibration()
            .join("fixtures/real_v2_x/fixture.toml")
            .is_file()
    );
}

/// A mixed run is recorded as accepted before its fixture reaches the corpus, so a failed promotion is retried.
#[test]
fn an_accepted_mixed_run_missing_from_the_corpus_is_promoted_later() {
    let guard = crate::evidence_bundle::tests::Dir::new("promote-mixed");
    let study = study(&guard);
    let original = study.fixtures().join("real_v2_x");
    fs::create_dir_all(&original).expect("fixture dir");
    fs::write(original.join("fixture.toml"), FIXTURE).expect("fixture.toml");
    let mut mixed = run();
    mixed.role = Role::Mixed;
    let config = super::model::StudyConfig::parse(include_str!(
        "../../../docs/validation/scenarios/diagnosis-v2.toml"
    ))
    .expect("config");
    super::driver::promote_missing_mixed(&study, "v2-test", &config, &[mixed], &[])
        .expect("promotion");
    assert!(
        study
            .calibration()
            .join("fixtures/real_v2_x/fixture.toml")
            .is_file()
    );
}
