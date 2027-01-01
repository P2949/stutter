use std::{fs::File, os::unix::fs::PermissionsExt};

use super::*;
use crate::autotune::research::{ProtonSource, ResearchTool, child_study::plan, tests::intent};

#[test]
fn the_records_are_written_under_their_plan_names_and_a_changed_one_is_found() {
    let root = tempfile::tempdir().expect("study");
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).expect("mode");
    let dir = File::open(root.path()).expect("dir");
    let uid = crate::syscall::geteuid();
    let mut intent = intent();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    let study = plan(&intent).expect("plan").remove(0);
    // A study from before the records has no manifest and is not judged by one.
    check(&dir, uid).expect("no manifest");

    write_new(
        &dir,
        "intent.json",
        &serde_json::to_vec(&intent).expect("json"),
    )
    .expect("intent");
    write(&dir, uid, &intent, &study).expect("records");

    for name in RECORDS.iter().chain([&MANIFEST]) {
        assert!(root.path().join(name).is_file(), "{name}");
    }
    check(&dir, uid).expect("as written");
    let design: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join("design.json")).expect("design"))
            .expect("json");
    assert_eq!(
        design["seed"].as_str(),
        intent.digest().expect("digest").get(..16)
    );
    std::fs::write(root.path().join("design.json"), b"{}").expect("change");
    assert!(check(&dir, uid).is_err());
    std::fs::remove_file(root.path().join("design.json")).expect("remove");
    assert!(check(&dir, uid).is_err());
}
