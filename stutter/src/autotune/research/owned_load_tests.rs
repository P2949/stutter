use super::*;

/// What the campaign starts holds no ambient capability, whatever its parent holds.
#[test]
fn a_child_started_without_ambient_capabilities_has_none() {
    let mut command = Command::new("cat");
    let output = crate::syscall::without_ambient_capabilities(&mut command)
        .arg("/proc/self/status")
        .output()
        .unwrap();
    let status = String::from_utf8(output.stdout).unwrap();
    let ambient = status
        .lines()
        .find_map(|line| line.strip_prefix("CapAmb:"))
        .expect("the kernel reports the ambient set");
    assert_eq!(ambient.trim().trim_start_matches('0'), "", "{ambient}");
}

/// A stand-in worker that only waits, so the tests do not load the machine.
fn waiting(_: u64, _: u32) -> Command {
    let mut command = Command::new("sleep");
    command.arg("30");
    command
}

#[test]
fn a_load_is_bounded_made_of_identified_processes_and_reaped_when_stopped() {
    let cpus = std::thread::available_parallelism().map_or(1, usize::from);
    let refused = |workers, seconds| OwnedLoad::start_with(workers, seconds, 100, &waiting).err();
    assert_eq!(refused(0, 5), Some("OwnedLoadSizeRefused"));
    assert_eq!(refused(MAX_WORKERS + 1, 5), Some("OwnedLoadSizeRefused"));
    assert_eq!(refused(cpus, 5), Some("OwnedLoadSizeRefused"));
    assert_eq!(refused(1, 0), Some("OwnedLoadDurationRefused"));
    assert_eq!(
        refused(1, MAX_SECONDS + 1),
        Some("OwnedLoadDurationRefused")
    );
    if cpus < 2 {
        return;
    }
    let mut load = OwnedLoad::start_with(1, 5, 100, &waiting).unwrap();
    assert_eq!(load.alive(), 1);
    let record = load.stop(130);
    let worker = &record.processes[0];
    assert_ne!(
        worker.pid, record.pid,
        "a separate process, not the campaign's own"
    );
    assert!(
        worker.start_ticks != 0 && !worker.cpus_allowed.is_empty() && !worker.cgroup.is_empty()
    );
    assert_eq!(record.pid.as_u32(), std::process::id());
    assert_eq!(
        (record.workers, record.started_unix, record.stopped_unix),
        (1, 100, 130)
    );
    assert!(record.all_joined);
    assert!(!Path::new(&format!("/proc/{}", worker.pid.as_u32())).exists());
    // Dropped without `stop`: killed and reaped by the drop.
    let load = OwnedLoad::start_with(1, 5, 100, &waiting).unwrap();
    let id = load.record.processes[0].pid.as_u32();
    drop(load);
    assert!(!Path::new(&format!("/proc/{id}")).exists());
}

#[test]
fn a_worker_stops_at_its_deadline_and_at_once_when_the_campaign_is_not_its_parent() {
    let parent = std::os::unix::process::parent_id();
    let started = Instant::now();
    assert!(run_worker(1, parent) > 0, "the worker did work");
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert!(started.elapsed() < Duration::from_secs(5));
    let started = Instant::now();
    assert_eq!(run_worker(30, parent.wrapping_add(1)), 0);
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn workers_are_spread_over_physical_cores_first_and_never_take_the_whole_machine() {
    // Eight logical CPUs, CPU n's sibling is n + 4.
    let siblings = |cpu: u32| vec![cpu % 4, cpu % 4 + 4];
    assert_eq!(
        placement(&[0, 1, 2, 3, 4, 5, 6, 7], siblings, 8),
        [0, 1, 2, 3]
    );
    // A game confined to two cores: their first threads, then their siblings.
    assert_eq!(placement(&[2, 3, 6, 7], siblings, 8), [2, 3, 6, 7]);
    // A small machine keeps one CPU free.
    assert_eq!(placement(&[0, 1], |cpu| vec![cpu], 2), [0]);
    assert!(placement(&[], siblings, 8).is_empty());
}

#[test]
fn the_io_worker_writes_its_own_new_file_until_its_deadline_and_removes_it() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("load.bin");
    let written = run_io_worker(1, std::os::unix::process::parent_id(), &file).unwrap();
    assert!(written > 0 && !file.exists());
    // An existing file is not the worker's to write.
    std::fs::write(&file, b"someone else's").unwrap();
    assert!(run_io_worker(1, std::os::unix::process::parent_id(), &file).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"someone else's");
}
