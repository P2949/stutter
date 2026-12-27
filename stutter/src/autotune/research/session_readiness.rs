//! Whether a session process is really ready, and really gone. A ready path that merely exists proves nothing about the
//! process just started: it must be a Unix socket whose listener, or a file whose holder, is in that process's own
//! process group. After teardown the group must be shown empty. A descendant that leaves its group by its own `setsid`
//! is outside what this can see.

use std::{io, os::unix::fs::FileTypeExt, path::Path};

/// A live non-zombie process's group from its `stat`; unreadable or malformed state is an error.
fn group_from_stat(read: io::Result<String>) -> io::Result<Option<u32>> {
    let stat = match read {
        Ok(stat) => stat,
        Err(error) if process_vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "malformed process stat");
    let mut fields = stat
        .rsplit_once(')')
        .ok_or_else(invalid)?
        .1
        .split_whitespace();
    let state = fields.next().ok_or_else(invalid)?;
    let _parent = fields.next().ok_or_else(invalid)?;
    let group = fields
        .next()
        .ok_or_else(invalid)?
        .parse::<u32>()
        .map_err(|_| invalid())?;
    // A zombie runs nothing.
    Ok((state != "Z").then_some(group))
}

fn group_of_at(proc_root: &Path, pid: u32) -> io::Result<Option<u32>> {
    group_from_stat(std::fs::read_to_string(
        proc_root.join(pid.to_string()).join("stat"),
    ))
}

/// The processes of `group` still running; any unreadable or malformed process state leaves emptiness unknown.
fn members_at(proc_root: &Path, group: u32) -> io::Result<Vec<u32>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(proc_root)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if group_of_at(proc_root, pid)? == Some(group) {
            found.push(pid);
        }
    }
    Ok(found)
}

pub(super) fn members(group: u32) -> io::Result<Vec<u32>> {
    members_at(Path::new("/proc"), group)
}

/// A member of `group` holds `path` open.
fn held_by(path: &Path, group: u32) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    let Ok(members) = members(group) else {
        return false;
    };
    members.into_iter().any(|pid| {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|target| target == real))
    })
}

/// A process as the kernel names it for one life: its number and its start time, so a number reused later is not it.
pub(super) type Identity = (u32, u64);

/// State, parent and start time out of one `stat` line. The start time is field 22, read by the repository's own parser
/// rather than a second count that once landed on the virtual size.
fn parse_stat(stat: &str) -> Option<(char, u32, u64)> {
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let parent = fields.next()?.parse().ok()?;
    let start = crate::process::snapshot::parse_proc_stat_starttime(stat)?;
    Some((state, parent, start))
}

/// What is known of one process life.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Life {
    /// That very life runs.
    Alive,
    /// Proven over: the process is gone, a zombie, or its number now names another life.
    Gone,
    /// Neither could be read: never taken for gone.
    Unknown,
}

fn life_in(read: std::io::Result<String>, identity: Identity) -> Life {
    match read {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Life::Gone,
        Err(_) => Life::Unknown,
        Ok(stat) => match parse_stat(&stat) {
            None => Life::Unknown,
            Some((state, _, start)) if state != 'Z' && start == identity.1 => Life::Alive,
            Some(_) => Life::Gone,
        },
    }
}

/// The proven state of that very process life.
pub(super) fn life(identity: Identity) -> Life {
    life_in(
        std::fs::read_to_string(format!("/proc/{}/stat", identity.0)),
        identity,
    )
}

/// The identity of the live process `pid` now, when it can be read.
pub(super) fn identity_of(pid: u32) -> Option<Identity> {
    let (state, _, start) = stat_of(pid)?;
    (state != 'Z').then_some((pid, start))
}

fn stat_of(pid: u32) -> Option<(char, u32, u64)> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// A process that ends while its `/proc` entry is being read is gone, not unreadable: the kernel answers ESRCH for an
/// entry that vanished after it was opened, as well as ENOENT for one that was already gone.
fn process_vanished(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// Every process now descended from `root` through parent links, whichever group or session it has made for itself, each
/// with the identity it has now. Read before the leader is stopped: a descendant that left the group by its own `setsid`
/// is still its descendant until then, and afterwards nothing names it.
fn process_at(proc_root: &Path, pid: u32) -> io::Result<Option<(char, u32, u64)>> {
    let stat = match std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")) {
        Ok(stat) => stat,
        Err(error) if process_vanished(&error) => return Ok(None),
        Err(error) => return Err(error),
    };
    parse_stat(&stat)
        .map(Some)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed process identity"))
}

fn descendants_at(proc_root: &Path, root: u32) -> io::Result<Vec<Identity>> {
    let mut parents: std::collections::BTreeMap<u32, (u32, u64)> =
        std::collections::BTreeMap::new();
    for entry in std::fs::read_dir(proc_root)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some((state, parent, start)) = process_at(proc_root, pid)?
            && state != 'Z'
        {
            parents.insert(pid, (parent, start));
        }
    }
    let mut found = Vec::new();
    let mut frontier = vec![root];
    while let Some(next) = frontier.pop() {
        for (pid, (parent, start)) in &parents {
            if *parent == next && !found.iter().any(|(seen, _)| seen == pid) {
                found.push((*pid, *start));
                frontier.push(*pid);
            }
        }
    }
    Ok(found)
}

pub(super) fn descendants(root: u32) -> io::Result<Vec<Identity>> {
    descendants_at(Path::new("/proc"), root)
}

/// Whether that very process, not another that took its number, may still run: only a proven end says no.
pub(super) fn alive(identity: Identity) -> bool {
    life(identity) != Life::Gone
}

/// End that very process: signalled through a descriptor opened on it and then checked to be the life named, so a number that
/// was reused in between is never signalled.
pub(super) fn kill(identity: Identity) {
    use std::os::fd::AsFd;
    let Ok(fd) = crate::syscall::pidfd_open(identity.0) else {
        return;
    };
    if life(identity) == Life::Alive {
        let _ = crate::syscall::pidfd_send_signal(fd.as_fd(), libc::SIGKILL);
    }
}

/// How long one readiness look waits for a socket whose backlog is full.
const SOCKET_PROBE: std::time::Duration = std::time::Duration::from_millis(250);

/// Whether what is at `path` was made ready by the process group `group`.
pub(super) fn ready(path: &Path, group: u32) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_socket() {
        let deadline = std::time::Instant::now() + SOCKET_PROBE;
        return crate::daemon::privilege::connect_before(path, deadline)
            .ok()
            .and_then(|stream| crate::syscall::unix_peer_credentials(&stream).ok())
            .is_some_and(|(pid, ..)| {
                group_of_at(Path::new("/proc"), pid).ok().flatten() == Some(group)
            });
    }
    meta.is_file() && held_by(path, group)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_process_that_ends_during_the_read_is_gone_not_unreadable() {
        assert!(process_vanished(&io::Error::from_raw_os_error(libc::ESRCH)));
        assert!(process_vanished(&io::Error::from_raw_os_error(
            libc::ENOENT
        )));
        assert!(!process_vanished(&io::Error::from_raw_os_error(
            libc::EACCES
        )));
    }

    fn line(vsize: u64, start: u64) -> String {
        format!(
            "42 (a b) S 1 42 42 0 -1 4 0 0 0 0 0 0 0 0 20 0 1 0 {start} {vsize} 9 18446744073709551615"
        )
    }

    #[test]
    fn the_start_time_is_field_22_not_the_virtual_size() {
        let (state, parent, start) = parse_stat(&line(999_999, 1234)).unwrap();
        assert_eq!((state, parent, start), ('S', 1, 1234));
        assert_eq!(parse_stat(&line(5, 1234)).unwrap().2, 1234);
    }

    #[test]
    fn a_changing_virtual_size_does_not_make_a_life_end() {
        let me = (42, 1234);
        assert_eq!(life_in(Ok(line(1, 1234)), me), Life::Alive);
        assert_eq!(life_in(Ok(line(777, 1234)), me), Life::Alive);
    }

    #[test]
    fn a_reused_number_a_zombie_and_a_vanished_process_are_proven_gone() {
        let me = (42, 1234);
        assert_eq!(life_in(Ok(line(1, 5678)), me), Life::Gone);
        assert_eq!(
            life_in(Ok(line(1, 1234).replace(") S ", ") Z ")), me),
            Life::Gone
        );
        let vanished = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(life_in(Err(vanished), me), Life::Gone);
    }

    #[test]
    fn an_unreadable_or_unparsable_state_is_never_taken_for_gone() {
        let me = (42, 1234);
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(life_in(Err(denied), me), Life::Unknown);
        assert_eq!(life_in(Ok("garbage".into()), me), Life::Unknown);
    }

    #[test]
    fn this_very_process_is_alive_by_its_own_identity() {
        let pid = std::process::id();
        let start = stat_of(pid).unwrap().2;
        assert_eq!(life((pid, start)), Life::Alive);
        assert_eq!(life((pid, start + 1)), Life::Gone);
    }

    #[test]
    fn unreadable_or_malformed_group_state_never_proves_empty() {
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        assert!(group_from_stat(Err(denied)).is_err());
        assert!(group_from_stat(Ok("malformed".into())).is_err());
        assert_eq!(
            group_from_stat(Err(io::Error::from(io::ErrorKind::NotFound))).unwrap(),
            None
        );
    }

    #[test]
    fn group_enumeration_distinguishes_empty_from_unknown_process_state() {
        let root = tempfile::tempdir().unwrap();
        let process = root.path().join("42");
        std::fs::create_dir(&process).unwrap();
        std::fs::write(process.join("stat"), line(1, 1234)).unwrap();
        assert_eq!(members_at(root.path(), 42).unwrap(), [42]);

        let unknown = root.path().join("43");
        std::fs::create_dir(&unknown).unwrap();
        std::fs::write(unknown.join("stat"), "not a proc stat").unwrap();
        assert!(members_at(root.path(), 42).is_err());
        std::fs::remove_dir_all(unknown).unwrap();

        let vanished = root.path().join("44");
        std::fs::create_dir(&vanished).unwrap();
        assert_eq!(members_at(root.path(), 42).unwrap(), [42]);
        std::fs::remove_dir_all(process).unwrap();
        assert!(members_at(root.path(), 42).unwrap().is_empty());
    }

    #[test]
    fn descendant_snapshot_refuses_when_a_numeric_process_identity_is_unknown() {
        let root = tempfile::tempdir().unwrap();
        let process = root.path().join("42");
        std::fs::create_dir(&process).unwrap();
        std::fs::write(process.join("stat"), "not a proc stat").unwrap();
        assert!(descendants_at(root.path(), 1).is_err());
        std::fs::remove_dir_all(process).unwrap();
        assert!(descendants_at(root.path(), 1).unwrap().is_empty());
    }
}
