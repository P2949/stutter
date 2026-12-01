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
