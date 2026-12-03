//! Whether a session process is really ready, and really gone. A ready path that merely exists proves nothing about the
//! process just started: it must be a Unix socket whose listener, or a file whose holder, is in that process's own
//! process group. After teardown the group must be shown empty. A descendant that leaves its group by its own `setsid`
//! is outside what this can see.

use std::{os::unix::fs::FileTypeExt, path::Path};

/// The process group of `pid` from its `stat`, `None` once it is gone or when unreadable.
fn group_of(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?;
    let group = fields.nth(1)?.parse().ok()?;
    // A zombie runs nothing.
    (state != "Z").then_some(group)
}

/// The processes of `group` still running.
pub(super) fn members(group: u32) -> Vec<u32> {
    std::fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|pid| group_of(*pid) == Some(group))
        .collect()
}

/// A member of `group` holds `path` open.
fn held_by(path: &Path, group: u32) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    members(group).into_iter().any(|pid| {
        std::fs::read_dir(format!("/proc/{pid}/fd"))
            .into_iter()
            .flatten()
            .flatten()
            .any(|fd| std::fs::read_link(fd.path()).is_ok_and(|target| target == real))
    })
}

/// A process as the kernel names it for one life: its number and its start time, so a number reused later is not it.
pub(super) type Identity = (u32, u64);

fn stat_of(pid: u32) -> Option<(char, u32, u64)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let parent = fields.next()?.parse().ok()?;
    // Field 22 is the start time: nineteen fields after the parent.
    let start = fields.nth(18)?.parse().ok()?;
    Some((state, parent, start))
}

/// Every process now descended from `root` through parent links, whichever group or session it has made for itself, each
/// with the identity it has now. Read before the leader is stopped: a descendant that left the group by its own `setsid`
/// is still its descendant until then, and afterwards nothing names it.
pub(super) fn descendants(root: u32) -> Vec<Identity> {
    let mut parents: std::collections::BTreeMap<u32, (u32, u64)> =
        std::collections::BTreeMap::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        if let Some((state, parent, start)) = stat_of(pid)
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
    found
}

/// Whether that very process, not another that took its number, still runs.
pub(super) fn alive(identity: Identity) -> bool {
    stat_of(identity.0).is_some_and(|(state, _, start)| state != 'Z' && start == identity.1)
}

/// End that very process: signalled through a descriptor opened on it and then checked to be the life named, so a number that
/// was reused in between is never signalled.
pub(super) fn kill(identity: Identity) {
    use std::os::fd::AsFd;
    let Ok(fd) = crate::syscall::pidfd_open(identity.0) else {
        return;
    };
    if alive(identity) {
        let _ = crate::syscall::pidfd_send_signal(fd.as_fd(), libc::SIGKILL);
    }
}

/// Whether what is at `path` was made ready by the process group `group`.
pub(super) fn ready(path: &Path, group: u32) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_socket() {
        return std::os::unix::net::UnixStream::connect(path)
            .ok()
            .and_then(|stream| crate::syscall::unix_peer_credentials(&stream).ok())
            .is_some_and(|(pid, ..)| group_of(pid) == Some(group));
    }
    meta.is_file() && held_by(path, group)
}
