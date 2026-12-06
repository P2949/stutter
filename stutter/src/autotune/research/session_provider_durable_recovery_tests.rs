//! Recovery settles a recorded cgroup through the same durable Requested, Emptied, removal sequence a live teardown uses, and the
//! record keeps every original obligation in each intermediate write (Audit 29 section 4).
use std::os::unix::fs::MetadataExt;

use super::*;
use crate::autotune::research::pressure_control::owned_load::load_cgroup::{PREFIX, SettlePhase};

/// A real directory standing in for the group, with the control files the settlement reads and writes. A tmpfs directory cannot
/// be removed with them in it, so these tests stop short of the removal: they prove what is written down before it.
fn fixture_group(parent: &std::path::Path, kill: bool, populated: u8) -> std::path::PathBuf {
    let path = parent.join(format!("{PREFIX}durable-fixture"));
    std::fs::create_dir(&path).unwrap();
    if kill {
        std::fs::write(path.join("cgroup.kill"), b"").unwrap();
    }
    std::fs::write(path.join("cgroup.procs"), b"").unwrap();
    std::fs::write(
        path.join("cgroup.events"),
        format!("populated {populated}\n"),
    )
    .unwrap();
    path
}

/// A record naming `group` in the Active phase together with obligations that must survive every intermediate write.
fn record_for(
    dir: &std::path::Path,
    group: &std::path::Path,
) -> (std::path::PathBuf, OwnedProcess) {
    let uid = crate::syscall::geteuid();
    let process = OwnedProcess {
        argv: vec![test_program(dir)],
        wait_for: None,
    };
    let meta = std::fs::metadata(group).unwrap();
    let left = Left {
        version: RECORD_VERSION,
        boot_id: boot_id().unwrap(),
        uid,
        planned: true,
        active: vec![],
        escaped: vec![],
        ready: vec![],
        stuck_paths: vec![dir.join("still-stuck")],
        leftover: vec![4_000_000],
        process_definition_sha256: process_definition_sha256(std::slice::from_ref(&process), uid)
            .unwrap(),
        cgroup: Some(CgroupIdentity {
            path: group.to_path_buf(),
            device: meta.dev(),
            inode: meta.ino(),
            phase: SettlePhase::Active,
        }),
        removed: None,
        binding: None,
    };
    let record = dir.join("session.json");
    std::fs::write(&record, serde_json::to_vec(&left).unwrap()).unwrap();
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    (record, process)
}

fn recover(
    record: std::path::PathBuf,
    process: OwnedProcess,
    parent: &std::path::Path,
) -> Result<CommandSession, &'static str> {
    CommandSession::new(vec![process], crate::syscall::geteuid())
        .unwrap()
        .with_test_cgroup_parent(parent.to_path_buf())
        .with_record(record)
}

fn on_disk(record: &std::path::Path) -> Left {
    serde_json::from_slice(&std::fs::read(record).unwrap()).unwrap()
}

#[test]
fn a_failed_recovery_leaves_the_original_obligations_with_the_phase_it_reached() {
    // Killing is impossible (no kill control): Requested was written first, with everything else the record held, and nothing
    // was cleared or removed.
    let (dir, parent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let group = fixture_group(parent.path(), false, 0);
    let (record, process) = record_for(dir.path(), &group);
    assert_eq!(
        recover(record.clone(), process, parent.path()).err(),
        Some("LongSessionTeardownUnproven")
    );
    let left = on_disk(&record);
    assert_eq!(left.cgroup.as_ref().unwrap().phase, SettlePhase::Requested);
    assert_eq!(left.leftover, [4_000_000]);
    assert_eq!(left.stuck_paths, [dir.path().join("still-stuck")]);
    assert!(left.planned);
    assert!(group.exists());

    // The group is killed but the kernel still shows it populated: it is never recorded Emptied.
    let (dir, parent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let group = fixture_group(parent.path(), true, 1);
    let (record, process) = record_for(dir.path(), &group);
    assert!(recover(record.clone(), process, parent.path()).is_err());
    let left = on_disk(&record);
    assert_eq!(left.cgroup.as_ref().unwrap().phase, SettlePhase::Requested);
    assert_eq!(left.leftover, [4_000_000]);
    assert!(group.exists());
}

#[test]
fn emptied_is_written_before_removal_is_attempted_and_a_failed_removal_keeps_everything() {
    let (dir, parent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let group = fixture_group(parent.path(), true, 0);
    let (record, process) = record_for(dir.path(), &group);
    // The control files keep this directory from being removed, as a failed removal would: the record already says Emptied, so a
    // later recovery may accept a removal that did finish, and still carries every obligation.
    assert!(recover(record.clone(), process, parent.path()).is_err());
    let left = on_disk(&record);
    assert_eq!(left.cgroup.as_ref().unwrap().phase, SettlePhase::Emptied);
    assert_eq!(left.leftover, [4_000_000]);
    assert_eq!(left.stuck_paths, [dir.path().join("still-stuck")]);
    assert!(left.planned);
    assert!(group.exists(), "a refused removal removes nothing else");
    // Repeat recovery after the group vanished completes from the durable Emptied proof, and then nothing about the group is owed.
    std::fs::remove_dir_all(&group).unwrap();
    let process = OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    };
    let recovered = recover(record.clone(), process, parent.path()).unwrap();
    assert!(recovered.cgroup.is_none());
    let left = on_disk(&record);
    assert!(left.cgroup.is_none());
    assert_eq!(
        left.leftover,
        [4_000_000],
        "unrelated obligations stay owed"
    );
}

#[test]
fn a_record_that_cannot_be_written_stops_recovery_before_anything_is_killed() {
    let (dir, parent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let group = fixture_group(parent.path(), true, 0);
    let (record, process) = record_for(dir.path(), &group);
    // A directory that refuses new files: the Requested write fails, so the kill control is never touched.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let result = recover(record.clone(), process, parent.path());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    if result.is_ok() {
        // Running as a user that ignores directory modes cannot show this refusal.
        return;
    }
    assert_eq!(std::fs::read(group.join("cgroup.kill")).unwrap(), b"");
    assert_eq!(on_disk(&record).cgroup.unwrap().phase, SettlePhase::Active);
}

#[test]
fn a_removed_group_stays_named_by_its_exact_generation_until_every_other_obligation_settles() {
    let (dir, parent) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let group = fixture_group(parent.path(), true, 0);
    let (record, process) = record_for(dir.path(), &group);
    assert!(recover(record.clone(), process, parent.path()).is_err());
    std::fs::remove_dir_all(&group).unwrap();
    let process = || OwnedProcess {
        argv: vec![test_program(dir.path())],
        wait_for: None,
    };
    // The removal finished with obligations still outstanding: the record no longer lists a live group but keeps the removed
    // generation, Emptied, beside what is still owed.
    let first = recover(record.clone(), process(), parent.path()).unwrap();
    let left = on_disk(&record);
    // The process dies here: what the record held at this instant is all that a restart will have.
    let crashed = std::fs::read(&record).unwrap();
    drop(first);
    let restart = |bytes: &[u8]| {
        std::fs::write(&record, bytes).unwrap();
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    assert!(left.cgroup.is_none());
    let removed = left
        .removed
        .clone()
        .expect("the removed generation is kept");
    assert_eq!(removed.phase, SettlePhase::Emptied);
    assert_eq!(left.leftover, [4_000_000]);
    // A restart after that crash point accepts the same removed generation and carries it forward unchanged.
    restart(&crashed);
    let second = recover(record.clone(), process(), parent.path()).unwrap();
    assert_eq!(on_disk(&record).removed, Some(removed.clone()));
    drop(second);
    // A different group standing at that name, or a parent that is gone, is not the proven removal.
    restart(&crashed);
    std::fs::create_dir(&removed.path).unwrap();
    assert!(recover(record.clone(), process(), parent.path()).is_err());
    assert_eq!(on_disk(&record).removed, Some(removed.clone()));
    std::fs::remove_dir(&removed.path).unwrap();
    restart(&crashed);
    let elsewhere = tempfile::tempdir().unwrap();
    assert!(recover(record.clone(), process(), elsewhere.path()).is_err());
    assert_eq!(on_disk(&record).removed, Some(removed));
}
