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
