use super::super::action_child::ChildTarget;

/// The pid's identity (start time and owner) from `/proc`, which a candidate must match to the frozen game process.
pub fn process_identity(pid: u32) -> Option<ChildTarget> {
    use std::os::unix::fs::MetadataExt;
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = stat.rsplit_once(')')?.1;
    let start_ticks: u64 = after.split_whitespace().nth(19)?.parse().ok()?;
    let uid = std::fs::metadata(format!("/proc/{pid}")).ok()?.uid();
    Some(ChildTarget {
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks,
        uid,
    })
}
