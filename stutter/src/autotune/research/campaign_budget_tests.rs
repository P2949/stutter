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
