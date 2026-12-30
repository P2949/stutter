//! Whether a thread named by id is still the thread that was recorded.

/// Whether a planned target thread has exited: its process is gone, or the thread is, or its id now names a thread
/// that started at another time. `expected_thread_start` is the thread's own start time, not its process's.
pub(super) fn recorded_thread_is_gone(
    tid: u32,
    process_pid: Option<u32>,
    expected_thread_start: Option<u64>,
) -> bool {
    let (Some(process_pid), Some(expected_thread_start)) = (process_pid, expected_thread_start)
    else {
        return false;
    };
    let tasks = std::path::Path::new("/proc")
        .join(process_pid.to_string())
        .join("task");
    if matches!(tasks.join(tid.to_string()).try_exists(), Ok(false)) {
        return true;
    }
    crate::process_tree::process_starttime_at(&tasks, tid)
        .is_some_and(|actual| actual != expected_thread_start)
}

/// What has become of a thread a token recorded.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum RecordedTask {
    /// The recorded thread, or one whose identity the token does not allow to be checked.
    Present,
    /// Its process or itself has exited, or its id now names a thread that started at another time.
    Gone,
    /// The thread id is there and who holds it cannot be read.
    Unknown,
}

pub(super) fn recorded_task(
    tid: u32,
    process_pid: Option<u32>,
    expected_process_start: Option<u64>,
    expected_thread_start: Option<u64>,
) -> RecordedTask {
    let (Some(process_pid), Some(expected_process_start)) = (process_pid, expected_process_start)
    else {
        return RecordedTask::Present;
    };
    let process_path = std::path::Path::new("/proc").join(process_pid.to_string());
    match process_path.try_exists() {
        Ok(true) => {}
        Ok(false) => return RecordedTask::Gone,
        Err(_) => return RecordedTask::Unknown,
    }
    let Some(actual_start) =
        crate::process_tree::process_starttime_at(std::path::Path::new("/proc"), process_pid)
    else {
        return RecordedTask::Unknown;
    };
    let tasks = process_path.join("task");
    if actual_start != expected_process_start {
        return RecordedTask::Gone;
    }
    match tasks.join(tid.to_string()).try_exists() {
        Ok(true) => {}
        Ok(false) => return RecordedTask::Gone,
        Err(_) => return RecordedTask::Unknown,
    }
    match expected_thread_start {
        Some(expected) => match crate::process_tree::process_starttime_at(&tasks, tid) {
            Some(actual) if actual == expected => RecordedTask::Present,
            Some(_) => RecordedTask::Gone,
            None => RecordedTask::Unknown,
        },
        None => RecordedTask::Present,
    }
}
