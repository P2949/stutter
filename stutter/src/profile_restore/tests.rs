//! Tests extracted from the parent module to keep production files below the architecture size gate.

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use stutter_core::ids::{Pid, Tid};

use super::{
    model::{PROFILE_RESTORE_SCHEMA_VERSION, ProfileRestoreState},
    *,
};

#[test]
fn durable_save_does_not_reuse_an_existing_predictable_temporary_file() {
    let root = crate::test_support::TestRoot::new("restore-temp-isolation");
    let path = root.join("restore.json");
    let occupied = path.with_extension("json.tmp");
    fs::write(&occupied, "unrelated existing temporary file").unwrap();
    save_restore_state(&path, &ProfileRestoreState::default()).unwrap();
    assert_eq!(
        fs::read_to_string(occupied).unwrap(),
        "unrelated existing temporary file"
    );
    assert_eq!(
        load_restore_state(&path).unwrap().schema_version,
        PROFILE_RESTORE_SCHEMA_VERSION
    );
}

#[test]
fn durable_save_failure_preserves_destination_and_cleans_only_its_own_temp() {
    let root = crate::test_support::TestRoot::new("restore-replace-failure");
    let path = root.join("restore.json");
    fs::create_dir(&path).unwrap();
    fs::write(path.join("retained"), "keep").unwrap();
    assert!(save_restore_state(&path, &ProfileRestoreState::default()).is_err());
    assert_eq!(fs::read_to_string(path.join("retained")).unwrap(), "keep");
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 1);
}

#[test]
fn restore_file_retirement_failure_is_reported_and_leaves_retry_evidence() {
    let root = crate::test_support::TestRoot::new("restore-retirement-failure");
    let path = root.join("restore.json");
    save_restore_state(&path, &ProfileRestoreState::default()).unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o500)).unwrap();

    let result = restore_saved(&path);

    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let error = result.unwrap_err().to_string();
    assert!(error.contains("was restored but its restore file could not be retired"));
    assert!(
        path.is_file(),
        "restore evidence must remain available for retry"
    );
}

#[test]
fn restore_nice_with_matching_identity() {
    let dir = temp_dir("profile-restore-nice-match");
    write_fake_task_stat(&dir, 10, 11, 100, 111);
    let state = ProfileRestoreState {
        schema_version: PROFILE_RESTORE_SCHEMA_VERSION,
        nice_records: vec![nice_record(11, 10, 100, 111, 5, 10)],
        ..ProfileRestoreState::default()
    };
    let mut restored = Vec::new();

    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| Ok(()),
        unknown_mask,
        |tid, nice| {
            restored.push((tid, nice));
            Ok(())
        },
        |_, _| Ok(()),
    );

    assert!(errors.is_empty());
    assert_eq!(summary.nice, 1);
    assert_eq!(restored, vec![(Tid::new(11), 5)]);
    fs::remove_dir_all(dir).ok();
}

#[test]
fn skip_nice_restore_on_tid_reuse() {
    let dir = temp_dir("profile-restore-nice-reuse");
    write_fake_task_stat(&dir, 10, 11, 100, 222);
    let state = ProfileRestoreState {
        schema_version: PROFILE_RESTORE_SCHEMA_VERSION,
        nice_records: vec![nice_record(11, 10, 100, 111, 5, 10)],
        ..ProfileRestoreState::default()
    };
    let mut restored = Vec::new();

    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| Ok(()),
        unknown_mask,
        |tid, nice| {
            restored.push((tid, nice));
            Ok(())
        },
        |_, _| Ok(()),
    );

    assert!(errors.is_empty());
    assert_eq!(summary.nice, 0);
    assert_eq!(summary.skipped_identity_mismatch, 1);
    assert!(restored.is_empty());
    fs::remove_dir_all(dir).ok();
}

#[test]
fn restore_ionice_with_matching_identity() {
    let dir = temp_dir("profile-restore-ionice-match");
    write_fake_task_stat(&dir, 10, 11, 100, 111);
    let state = ProfileRestoreState {
        schema_version: PROFILE_RESTORE_SCHEMA_VERSION,
        ionice_records: vec![ionice_record(11, 10, 100, 111, 0, 16388)],
        ..ProfileRestoreState::default()
    };
    let mut restored = Vec::new();

    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| Ok(()),
        unknown_mask,
        |_, _| Ok(()),
        |tid, ioprio| {
            restored.push((tid, ioprio));
            Ok(())
        },
    );

    assert!(errors.is_empty());
    assert_eq!(summary.ionice, 1);
    assert_eq!(restored, vec![(Tid::new(11), 0)]);
    fs::remove_dir_all(dir).ok();
}

#[test]
fn profile_restore_v2_typed_ids_preserve_numeric_json_shape() {
    let nice = NiceRestoreRecordV2 {
        tid: Tid::new(11),
        process_pid: Some(Pid::new(10)),
        process_starttime_ticks: Some(100),
        task_starttime_ticks: Some(111),
        comm: Some("task".to_owned()),
        original_nice: 5,
        applied_nice: 10,
    };

    let json = serde_json::to_value(&nice).unwrap();
    assert_eq!(json["tid"], 11);
    assert_eq!(json["process_pid"], 10);

    let decoded: NiceRestoreRecordV2 = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.tid, Tid::new(11));
    assert_eq!(decoded.process_pid, Some(Pid::new(10)));

    let ionice = IoPrioRestoreRecordV2 {
        tid: Tid::new(12),
        process_pid: Some(Pid::new(10)),
        process_starttime_ticks: Some(100),
        task_starttime_ticks: Some(112),
        comm: Some("io-task".to_owned()),
        original_ioprio: 0,
        applied_ioprio: 16_388,
    };

    let json = serde_json::to_value(&ionice).unwrap();
    assert_eq!(json["tid"], 12);
    assert_eq!(json["process_pid"], 10);

    let decoded: IoPrioRestoreRecordV2 = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.tid, Tid::new(12));
    assert_eq!(decoded.process_pid, Some(Pid::new(10)));
}

#[test]
fn skip_ionice_restore_on_tid_reuse() {
    let dir = temp_dir("profile-restore-ionice-reuse");
    write_fake_task_stat(&dir, 10, 11, 999, 111);
    let state = ProfileRestoreState {
        schema_version: PROFILE_RESTORE_SCHEMA_VERSION,
        ionice_records: vec![ionice_record(11, 10, 100, 111, 0, 16388)],
        ..ProfileRestoreState::default()
    };

    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| Ok(()),
        unknown_mask,
        |_, _| Ok(()),
        |_, _| Ok(()),
    );

    assert!(errors.is_empty());
    assert_eq!(summary.ionice, 0);
    assert_eq!(summary.skipped_identity_mismatch, 1);
    fs::remove_dir_all(dir).ok();
}

fn nice_record(
    tid: u32,
    process_pid: u32,
    process_starttime_ticks: u64,
    task_starttime_ticks: u64,
    original_nice: i32,
    applied_nice: i32,
) -> NiceRestoreRecordV2 {
    NiceRestoreRecordV2 {
        tid: tid.into(),
        process_pid: Some(process_pid.into()),
        process_starttime_ticks: Some(process_starttime_ticks),
        task_starttime_ticks: Some(task_starttime_ticks),
        comm: Some("task".to_owned()),
        original_nice,
        applied_nice,
    }
}

fn ionice_record(
    tid: u32,
    process_pid: u32,
    process_starttime_ticks: u64,
    task_starttime_ticks: u64,
    original_ioprio: i32,
    applied_ioprio: i32,
) -> IoPrioRestoreRecordV2 {
    IoPrioRestoreRecordV2 {
        tid: tid.into(),
        process_pid: Some(process_pid.into()),
        process_starttime_ticks: Some(process_starttime_ticks),
        task_starttime_ticks: Some(task_starttime_ticks),
        comm: Some("task".to_owned()),
        original_ioprio,
        applied_ioprio,
    }
}

fn write_fake_task_stat(
    proc_root: &Path,
    process_pid: u32,
    tid: u32,
    process_starttime: u64,
    task_starttime: u64,
) {
    let process_dir = proc_root.join(process_pid.to_string());
    fs::create_dir_all(process_dir.join("task").join(tid.to_string())).unwrap();
    fs::write(
        process_dir.join("stat"),
        fake_stat("process", process_starttime),
    )
    .unwrap();
    fs::write(
        process_dir.join("task").join(tid.to_string()).join("stat"),
        fake_stat("task", task_starttime),
    )
    .unwrap();
}

fn fake_stat(comm: &str, starttime: u64) -> String {
    let mut fields = vec!["0".to_owned(); 18];
    fields.push(starttime.to_string());
    format!("1 ({comm}) S {}\n", fields.join(" "))
}

fn temp_dir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "stutter-{name}-{}-{}",
        std::process::id(),
        crate::audit::unix_nanos_now()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// A task that exited between identity verification and the ownership read.
fn unknown_mask(_: stutter_core::ids::Tid) -> std::io::Result<crate::affinity::CpuMask> {
    Err(std::io::Error::from_raw_os_error(libc::ESRCH))
}

#[test]
fn an_affinity_changed_by_someone_else_is_preserved_not_overwritten() {
    use crate::affinity::CpuMask;
    let dir = std::env::temp_dir().join(format!("stutter-ownership-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("42/task/42")).unwrap();
    std::fs::write(
        dir.join("42/stat"),
        "42 (game) S 1 1 1 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0 0\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("42/task/42/stat"),
        "42 (game) S 1 1 1 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0 0\n",
    )
    .unwrap();
    let record = |applied: &str| crate::affinity::AffinityRecord {
        tid: 42_u32.into(),
        process_pid: Some(42_u32.into()),
        process_starttime_ticks: Some(100),
        task_starttime_ticks: Some(100),
        original_mask: CpuMask::parse("0").unwrap(),
        applied_mask: CpuMask::parse(applied).unwrap(),
    };
    let external = CpuMask::parse("0-1").unwrap();
    let mut written = Vec::new();

    let state = ProfileRestoreState {
        affinity_records: vec![record("1")],
        ..ProfileRestoreState::default()
    };
    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |tid, mask| {
            written.push((tid, mask.clone()));
            Ok(())
        },
        |_| Ok(external.clone()),
        |_, _| Ok(()),
        |_, _| Ok(()),
    );
    assert!(errors.is_empty());
    assert!(
        written.is_empty(),
        "overwrote an external owner: {written:?}"
    );
    assert_eq!(summary.skipped_externally_changed, 1);

    // Still the value Stutter applied: it owns it, so the original comes back.
    let live = std::cell::RefCell::new(CpuMask::parse("1").unwrap());
    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |tid, mask| {
            written.push((tid, mask.clone()));
            *live.borrow_mut() = mask.clone();
            Ok(())
        },
        |_| Ok(live.borrow().clone()),
        |_, _| Ok(()),
        |_, _| Ok(()),
    );
    assert!(errors.is_empty());
    assert_eq!(summary.affinity, 1);
    assert_eq!(written.len(), 1);

    // A write the kernel takes and narrows restores nothing.
    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| Ok(()),
        |_| Ok(CpuMask::parse("1").unwrap()),
        |_, _| Ok(()),
        |_, _| Ok(()),
    );
    assert_eq!((summary.affinity, summary.errors, errors.len()), (0, 1, 1));
    assert!(errors[0].to_string().contains("reads 1 after writing 0"));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The retry of a restore a cpuset narrowed: what the first try left is Stutter's, not another's change.
#[test]
fn a_narrowed_restore_is_retried_and_not_taken_for_an_external_change() {
    use crate::affinity::CpuMask;
    let dir = std::env::temp_dir().join(format!("stutter-narrowed-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("42/task/42")).unwrap();
    let stat = "42 (game) S 1 1 1 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0 0\n";
    std::fs::write(dir.join("42/stat"), stat).unwrap();
    std::fs::write(dir.join("42/task/42/stat"), stat).unwrap();
    let mask = |text: &str| CpuMask::parse(text).unwrap();
    let mut state = ProfileRestoreState {
        affinity_records: vec![crate::affinity::AffinityRecord {
            tid: 42_u32.into(),
            process_pid: Some(42_u32.into()),
            process_starttime_ticks: Some(100),
            task_starttime_ticks: Some(100),
            original_mask: mask("0-3"),
            applied_mask: mask("3"),
        }],
        ..ProfileRestoreState::default()
    };
    // A cpuset of CPUs 0 and 1 takes the write and narrows it.
    let restore = |state: &ProfileRestoreState| {
        let live = std::cell::RefCell::new(state.affinity_records[0].applied_mask.clone());
        restore_all_at_with_ops(
            &dir,
            state,
            |_, _| {
                *live.borrow_mut() = CpuMask::parse("0-1").unwrap();
                Ok(())
            },
            |_| Ok(live.borrow().clone()),
            |_, _| Ok(()),
            |_, _| Ok(()),
        )
    };
    let (first, _) = restore(&state);
    assert_eq!(first.errors, 1);
    crate::affinity::own_left_masks(state.affinity_records.iter_mut(), &first.left);
    assert_eq!(state.affinity_records[0].applied_mask, mask("0-1"));

    let (second, errors) = restore(&state);
    assert_eq!(second.skipped_externally_changed, 0);
    assert_eq!((second.errors, errors.len()), (1, 1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_affinity_whose_owner_cannot_be_established_is_never_written() {
    use crate::affinity::CpuMask;
    let dir = std::env::temp_dir().join(format!("stutter-unreadable-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("42/task/42")).unwrap();
    let stat = "42 (game) S 1 1 1 0 0 0 0 0 0 0 0 0 0 0 20 0 1 0 100 0 0 0\n";
    std::fs::write(dir.join("42/stat"), stat).unwrap();
    std::fs::write(dir.join("42/task/42/stat"), stat).unwrap();
    let state = ProfileRestoreState {
        affinity_records: vec![crate::affinity::AffinityRecord {
            tid: 42_u32.into(),
            process_pid: Some(42_u32.into()),
            process_starttime_ticks: Some(100),
            task_starttime_ticks: Some(100),
            original_mask: CpuMask::parse("0").unwrap(),
            applied_mask: CpuMask::parse("1").unwrap(),
        }],
        ..ProfileRestoreState::default()
    };
    let mut written = 0;
    crate::actions::disposition::RollbackDisposition::reset();
    let (summary, errors) = restore_all_at_with_ops(
        &dir,
        &state,
        |_, _| {
            written += 1;
            Ok(())
        },
        |_| Err(std::io::Error::from_raw_os_error(libc::EACCES)),
        |_, _| Ok(()),
        |_, _| Ok(()),
    );
    assert_eq!(written, 0, "unknown ownership is not permission to write");
    assert_eq!(errors.len(), 1);
    assert_eq!(summary.errors, 1);
    assert_eq!(
        crate::actions::disposition::RollbackDisposition::take().unresolved,
        1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The whole record is read and its version checked before anything is written back, and an unreadable existing record
/// stops an apply at the save that precedes its first change.
#[test]
fn a_record_that_cannot_be_read_whole_restores_nothing_and_blocks_a_new_apply() {
    let dir = temp_dir("unreadable-record");
    let path = dir.join("restore.json");
    let newer = format!(
        r#"{{"schema_version":{},"affinity_records":[]}}"#,
        PROFILE_RESTORE_SCHEMA_VERSION + 1
    );
    // A valid first record followed by a broken one is not half a restore.
    let broken = format!(
        r#"{{"schema_version":{PROFILE_RESTORE_SCHEMA_VERSION},"nice_records":[{{"tid":1,"original_nice":0}},{{"tid":"#
    );
    for text in [newer, broken] {
        fs::write(&path, &text).unwrap();
        assert!(super::restore_saved(&path).is_err(), "{text}");
        assert!(super::save::save_merged_restore_state(&path, &[], &[], &[], false).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_accepted_resync_drops_only_that_tokens_records() {
    let dir = std::env::temp_dir().join(format!(
        "stutter-settle-{}-{}",
        std::process::id(),
        crate::audit::unix_nanos_now()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("restore.json");
    // Beyond any live task id, so nothing is written to anything.
    let gone = |tid: u32| NiceRestoreRecordV2 {
        tid: Tid::from(tid),
        process_pid: None,
        process_starttime_ticks: None,
        task_starttime_ticks: Some(7),
        comm: None,
        original_nice: 0,
        applied_nice: 5,
    };
    super::save_merged_restore_state(
        &path,
        &[],
        &[gone(900_000_001), gone(900_000_002)],
        &[],
        true,
    )
    .unwrap();

    assert!(super::settle_and_forget(&path, &[]).is_err());
    super::settle_and_forget(&path, &[(Tid::from(900_000_001), Some(7))]).unwrap();
    let kept = super::load_restore_state(&path).unwrap().nice_records;
    assert_eq!(kept, vec![gone(900_000_002)]);

    super::settle_and_forget(&path, &[(Tid::from(900_000_002), Some(7))]).unwrap();
    assert!(!path.exists());
    std::fs::remove_dir_all(dir).unwrap();
}

/// The production restore itself keeps what a narrowed write left as Stutter's: a mask naming a CPU this machine does
/// not have is narrowed by the kernel like a cpuset narrows one.
#[test]
fn a_narrowed_restore_writes_what_it_left_back_to_the_restore_file() {
    let mut child = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    let tid: stutter_core::ids::Tid = child.id().into();
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", child.id())).unwrap();
    let started: u64 = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .nth(19)
        .unwrap()
        .parse()
        .unwrap();
    let current = crate::affinity::read_allowed_mask(tid).unwrap();
    let absent = crate::affinity::CpuMask::parse("0-1023").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("restore.json");
    let state = ProfileRestoreState {
        affinity_records: vec![crate::affinity::AffinityRecord {
            tid,
            process_pid: Some(child.id().into()),
            process_starttime_ticks: Some(started),
            task_starttime_ticks: Some(started),
            original_mask: absent.clone(),
            applied_mask: current,
        }],
        ..ProfileRestoreState::default()
    };
    super::save::save_restore_state(&path, &state).unwrap();

    assert!(restore_saved(&path).is_err());
    let kept = load_restore_state(&path).unwrap();
    let left = crate::affinity::read_allowed_mask(tid).unwrap();
    assert_ne!(left, absent);
    assert_eq!(kept.affinity_records[0].applied_mask, left);
    assert_eq!(kept.affinity_records[0].original_mask, absent);
    child.kill().unwrap();
    child.wait().unwrap();
}
