//! The cgroup the resident observer records a game window under, read from the process itself.

/// The unified-hierarchy cgroup of a process from its own `/proc/<pid>/cgroup`, empty when it cannot be read.
pub(super) fn cgroup_of(pid: u32) -> String {
    let read = std::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
        })
        .unwrap_or_default();
    // A fixture whose game is not a real process names the cgroup it stands in.
    #[cfg(test)]
    if read.is_empty() {
        return TEST_CGROUP
            .with(|slot| slot.borrow().clone())
            .unwrap_or_default();
    }
    read
}

#[cfg(test)]
thread_local! {
    /// The cgroup a fixture game stands in, for a pid that has none to read.
    pub(crate) static TEST_CGROUP: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}
