use std::{fs, path::Path};

use super::{
    driver::{STUDY_ROOT, locate},
    inspect::COMPLETE_MARKER,
    store::{StudyDir, StudyHeader},
};

fn study(root: &Path, name: &str, created_unix_ms: u64, finished: bool) {
    let dir = StudyDir(root.join(STUDY_ROOT).join(name));
    fs::create_dir_all(&dir.0).unwrap();
    dir.save_header(&StudyHeader {
        schema_version: 1,
        study_id: name.into(),
        base_commit: "a".repeat(40),
        config_sha256: "0".repeat(64),
        companion_campaign: "c".into(),
        frozen: Default::default(),
        imports: vec![],
        created_unix_ms,
    })
    .unwrap();
    if finished {
        fs::write(dir.0.join(COMPLETE_MARKER), b"").unwrap();
    }
}

fn located(root: &Path) -> String {
    locate(root, None)
        .unwrap()
        .0
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn the_default_study_is_the_newest_unfinished_one_and_only_then_the_newest_finished() {
    let root = std::env::temp_dir().join(format!("stutter-locate-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(&root).unwrap();
    // Nothing yet: the error names the remedy.
    let error = locate(&root, None).err().unwrap();
    assert!(format!("{error:#}").contains("diagnosis-study init"));

    // Only finished studies: the newest of them by creation time, not by name.
    study(&root, "z-old", 100, true);
    study(&root, "a-new", 300, true);
    assert_eq!(located(&root), "a-new");

    // A study that is not finished wins over any finished one, even a newer one.
    study(&root, "m-open-old", 200, false);
    assert_eq!(located(&root), "m-open-old");
    study(&root, "b-open-new", 250, false);
    assert_eq!(located(&root), "b-open-new");

    // A directory without a readable header is ignored, never chosen.
    fs::create_dir_all(root.join(STUDY_ROOT).join("zz-broken")).unwrap();
    assert_eq!(located(&root), "b-open-new");

    // An explicit path wins over everything, relative to the root.
    let explicit = locate(&root, Some("elsewhere".into())).unwrap();
    assert_eq!(explicit.0, root.join("elsewhere"));
    fs::remove_dir_all(&root).unwrap();
}
