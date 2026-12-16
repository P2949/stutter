use super::*;

#[test]
fn verify_reports_exited_task_as_warning_not_crash() {
    let proc_root = temp_dir("proc-exited-verify");
    let cgroup_root = temp_dir("cgroup-exited-verify");
    write_fake_cgroup(&cgroup_root, "/stutter/game.slice");

    let state = action_for(&cgroup_root, 42)
        .verify_at(&proc_root, &CgroupPlacementPolicy::default())
        .unwrap();

    assert!(!state.applied);
    assert_eq!(state.checked_tasks, 0);
    assert_eq!(state.affected_tasks, 0);
    assert!(state.warnings.iter().any(|warning| {
        warning
            .message
            .contains("exited before cgroup placement verify")
    }));

    fs::remove_dir_all(proc_root).ok();
    fs::remove_dir_all(cgroup_root).ok();
}

#[test]
fn the_snapshot_records_the_owning_process_start_time() {
    let proc_root = temp_dir("proc-process-start");
    write_fake_task(&proc_root, 100, "leader", 5_000, "/user.slice");
    write_fake_task(&proc_root, 101, "worker", 5_500, "/user.slice");
    let target = |tid: u32, pid: Option<u32>| TaskIdentity {
        tid: tid.into(),
        process_pid: pid.map(Into::into),
        starttime_ticks: None,
        comm: None,
    };

    let leader =
        super::super::procfs::read_target_snapshot_at(&proc_root, &target(100, Some(100))).unwrap();
    let worker =
        super::super::procfs::read_target_snapshot_at(&proc_root, &target(101, Some(100))).unwrap();
    let unknown =
        super::super::procfs::read_target_snapshot_at(&proc_root, &target(101, None)).unwrap();
    let gone =
        super::super::procfs::read_target_snapshot_at(&proc_root, &target(101, Some(999))).unwrap();

    assert_eq!(leader.process_starttime_ticks, Some(5_000));
    assert_eq!(worker.process_starttime_ticks, Some(5_000));
    assert_eq!(unknown.process_starttime_ticks, None);
    assert_eq!(gone.process_starttime_ticks, None);
    fs::remove_dir_all(proc_root).ok();
}
