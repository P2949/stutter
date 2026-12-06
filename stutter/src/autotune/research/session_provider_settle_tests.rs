use std::os::unix::fs::MetadataExt;

use super::*;
use crate::autotune::research::pressure_control::owned_load::load_cgroup::{PREFIX, SettlePhase};

/// A record that names a cgroup in `phase` under `parent`, written the way a crashed session would have left it.
fn crashed_record(
    dir: &std::path::Path,
    parent: &std::path::Path,
    phase: Option<SettlePhase>,
    identity: (u64, u64),
) -> (std::path::PathBuf, OwnedProcess) {
    let uid = crate::syscall::geteuid();
    let process = OwnedProcess {
        argv: vec![test_program(dir)],
        wait_for: None,
    };
    let value = Left {
        version: RECORD_VERSION,
        boot_id: boot_id().unwrap(),
        uid,
        planned: false,
        active: vec![],
        escaped: vec![],
        ready: vec![],
        stuck_paths: vec![],
        leftover: vec![],
        process_definition_sha256: process_definition_sha256(std::slice::from_ref(&process), uid)
            .unwrap(),
        cgroup: None,
        removed: None,
        binding: None,
    };
    let mut left: serde_json::Value = serde_json::to_value(&value).unwrap();
    let mut cgroup = serde_json::json!({
        "path": parent.join(format!("{PREFIX}crash-fixture")),
        "device": identity.0,
        "inode": identity.1,
    });
    if let Some(phase) = phase {
        cgroup["phase"] = serde_json::to_value(phase).unwrap();
    }
    left["cgroup"] = cgroup;
    let record = dir.join("session.json");
    std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    (record, process)
}

fn recover(
    dir: &std::path::Path,
    parent: &std::path::Path,
    phase: Option<SettlePhase>,
    identity: (u64, u64),
) -> Result<CommandSession, &'static str> {
    let (record, process) = crashed_record(dir, parent, phase, identity);
    CommandSession::new(vec![process], crate::syscall::geteuid())
        .unwrap()
        .with_test_cgroup_parent(parent.to_path_buf())
        .with_record(record)
}

#[test]
fn a_removal_that_finished_before_the_record_was_cleared_is_recovered_only_after_durable_emptiness()
{
    let dir = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    // The group is gone. Only a record that had shown it empty before the removal accepts that.
    let mut recovered = recover(
        dir.path(),
        parent.path(),
        Some(SettlePhase::Emptied),
        (1, 2),
    )
    .unwrap();
    assert!(recovered.children.is_empty(), "recovery starts no process");
    assert_eq!(recovered.stop(), Ok(()));
    for phase in [
        None,
        Some(SettlePhase::Active),
        Some(SettlePhase::Requested),
    ] {
        let again = tempfile::tempdir().unwrap();
        assert_eq!(
            recover(again.path(), parent.path(), phase, (1, 2)).err(),
            Some("LongSessionTeardownUnproven"),
            "a group never shown empty and now missing is not settled ({phase:?})"
        );
    }
}

#[test]
fn a_missing_group_is_not_settled_when_its_parent_is_gone_or_a_replacement_stands_in_its_place() {
    let dir = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    let gone = parent.path().join("vanished-parent");
    assert_eq!(
        recover(dir.path(), &gone, Some(SettlePhase::Emptied), (1, 2)).err(),
        Some("LongSessionTeardownUnproven")
    );
    // Another generation under the same name is never removed or accepted as the settled one.
    let replacement = parent.path().join(format!("{PREFIX}crash-fixture"));
    std::fs::create_dir(&replacement).unwrap();
    std::fs::write(replacement.join("foreign-marker"), b"preserve").unwrap();
    let foreign = std::fs::metadata(&replacement).unwrap();
    assert_eq!(
        recover(
            dir.path(),
            parent.path(),
            Some(SettlePhase::Emptied),
            (foreign.dev(), foreign.ino() + 1)
        )
        .err(),
        Some("LongSessionTeardownUnproven")
    );
    assert_eq!(
        std::fs::read(replacement.join("foreign-marker")).unwrap(),
        b"preserve"
    );
}

#[test]
fn a_cgroup_is_never_removed_before_it_was_shown_empty() {
    let parent = tempfile::tempdir().unwrap();
    let mut group =
        crate::autotune::research::pressure_control::owned_load::load_cgroup::LoadCgroup::under(
            parent.path(),
        )
        .unwrap()
        .recorded();
    let identity = group.identity().unwrap();
    assert_eq!(identity.phase, SettlePhase::Active);
    assert!(group.begin_settle());
    assert_eq!(group.identity().unwrap().phase, SettlePhase::Requested);
    assert!(
        !group.remove(),
        "removal is refused from a phase that is not Emptied"
    );
    assert!(identity.path.exists());
    // Dropping a record-owned group leaves it for the record to recover instead of removing it unrecorded.
    drop(group);
    assert!(identity.path.exists());
}
