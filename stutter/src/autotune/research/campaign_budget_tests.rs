use std::os::unix::fs::PermissionsExt;

use super::*;

fn private_dir(parent: &std::path::Path, name: &str) -> (std::path::PathBuf, File) {
    let path = parent.join(name);
    std::fs::create_dir(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let file = File::open(&path).unwrap();
    (path, file)
}

fn uid() -> u32 {
    crate::syscall::geteuid()
}

#[test]
fn children_are_charged_what_they_recorded_and_an_unrecorded_one_the_whole_active_budget() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    let studies_path = root.path().join("studies");

    // Nothing has run: nothing is spent.
    assert_eq!(spent(&studies, uid(), 1000).unwrap(), Spent::default());

    // Two children recorded their own use; the campaign has spent the sum.
    for (name, active) in [("aaaaaaaaaaaaaaaa", 300), ("bbbbbbbbbbbbbbbb", 450)] {
        let (_, study) = private_dir(&studies_path, name);
        let (_, evidence) = private_dir(&studies_path.join(name), "evidence");
        record(&study, &evidence, uid(), active).unwrap();
    }
    assert_eq!(
        spent(&studies, uid(), 1000).unwrap().active_seconds,
        750,
        "the children's use adds up; it does not reset per child"
    );

    // A child that left no record (a crash, or one still running at a restart) has an unknown cost.
    private_dir(&studies_path, "cccccccccccccccc");
    assert_eq!(spent(&studies, uid(), 1000).unwrap().active_seconds, 1750);
}

#[test]
fn a_recorded_budget_cannot_be_rewritten_to_something_else() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, study) = private_dir(root.path(), "study");
    let (_, evidence) = private_dir(&root.path().join("study"), "evidence");
    record(&study, &evidence, uid(), 100).unwrap();
    // The same record again is fine (a retried write); a different one is refused.
    record(&study, &evidence, uid(), 100).unwrap();
    assert!(record(&study, &evidence, uid(), 5).is_err());
}

#[test]
fn evidence_files_are_refused_before_writing_when_the_campaign_budget_has_no_room() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let study = tmp.path().join("studies").join("0123456789abcdef");
    std::fs::create_dir_all(&study).unwrap();
    for path in [
        tmp.path().to_path_buf(),
        tmp.path().join("studies"),
        study.clone(),
    ] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let open =
        |path: &std::path::Path| File::from(crate::syscall::open_dir_no_symlinks(path).unwrap());
    let (studies, dir) = (open(&tmp.path().join("studies")), open(&study));
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = crate::syscall::geteuid();
    parent.max_evidence_bytes = 1_000;
    let files = vec![("a.json".to_owned(), vec![b'x'; 600])];
    ensure_room(&studies, &dir, &parent, &files).unwrap();
    std::fs::write(study.join("a.json"), &files[0].1).unwrap();
    std::fs::set_permissions(study.join("a.json"), std::fs::Permissions::from_mode(0o600)).unwrap();
    // A retry of the file already written is not charged twice; another 600 bytes do not fit.
    ensure_room(&studies, &dir, &parent, &files).unwrap();
    let more = vec![("b.json".to_owned(), vec![b'y'; 600])];
    let error = ensure_room(&studies, &dir, &parent, &more).unwrap_err();
    assert!(error.is::<crate::autotune::research::report_store::EvidenceBudgetExceeded>());
}

/// The campaign's own files beside its studies are written to the same disk under the same cap.
#[test]
fn the_campaigns_own_files_count_toward_the_evidence_cap() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    assert_eq!(spent(&studies, uid(), 1_000).unwrap().evidence_bytes, 0);
    std::fs::write(
        root.path().join("oracle-truth-campaign.json"),
        vec![b'x'; 700],
    )
    .unwrap();
    let (nested, _) = private_dir(root.path(), "export-partial");
    std::fs::write(nested.join("report.json"), vec![b'y'; 300]).unwrap();
    assert_eq!(spent(&studies, uid(), 1_000).unwrap().evidence_bytes, 1_000);
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    parent.max_evidence_bytes = 999;
    assert_eq!(
        replay(&studies, uid(), &parent, &Default::default()).as_deref(),
        Some("CampaignEvidenceBytesExceeded")
    );
    parent.max_evidence_bytes = 1_000;
    assert_eq!(replay(&studies, uid(), &parent, &Default::default()), None);
}

/// Every try a study ran, the failed and the interrupted ones too, is charged from the times it wrote when it was sealed;
/// a record that charged less, or a try with no times, is not a clean replay.
#[test]
fn a_study_that_charged_less_than_its_tries_ran_is_an_understated_spend() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, studies) = private_dir(root.path(), "studies");
    let (study_path, _) = private_dir(&root.path().join("studies"), "0123456789abcdef");
    private_dir(&study_path, "evidence");
    let (dispatch_path, _) = private_dir(&study_path, "dispatch");
    let times = |dir: &str, body: &str| {
        let (path, _) = private_dir(&dispatch_path, dir);
        std::fs::write(path.join("attempt-times.json"), body).unwrap();
        std::fs::set_permissions(
            path.join("attempt-times.json"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    };
    // A completed try of 60 s and an interrupted retry of 40 s: 61 + 41 charged seconds.
    times(
        "0001",
        r#"{"schema":1,"started_unix":100,"sealed_unix":160,"monotonic_elapsed_ms":60000}"#,
    );
    times(
        "0001r1",
        r#"{"schema":1,"started_unix":200,"sealed_unix":240,"monotonic_elapsed_ms":39000}"#,
    );
    let record = |seconds: u64| {
        let path = study_path.join("budget.json");
        let _ = std::fs::remove_file(&path);
        std::fs::write(
            &path,
            format!(r#"{{"active_seconds":{seconds},"evidence_bytes":0}}"#),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    let mut parent = crate::autotune::research::tests::intent();
    parent.uid = uid();
    // Only the completed try was charged.
    record(61);
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetActiveSecondsUnderstated"))
    );
    record(102);
    assert_eq!(replay(&studies, uid(), &parent, &Default::default()), None);
    // A try that left no times is charged the whole attempt window.
    private_dir(&dispatch_path, "0002");
    assert!(
        replay(&studies, uid(), &parent, &Default::default())
            .is_some_and(|why| why.starts_with("BudgetActiveSecondsUnderstated"))
    );
}
