//! A pidfd for the process at the other end of a connected Unix socket (`SO_PEERPIDFD`, Linux 6.5).
//!
//! `SO_PEERCRED` hands back a bare pid that can be recycled before the caller reads `/proc`. The
//! pidfd the kernel attaches to the connection stays bound to that one process, so a pid read from
//! it is the connected peer or the read fails; it is never a different process that took the number.

use std::{
    io, mem,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::net::UnixStream,
    },
};

/// The peer's pidfd, or the error the kernel gives (`ENOPROTOOPT` on a kernel without the option).
pub fn unix_peer_pidfd(socket: &UnixStream) -> io::Result<OwnedFd> {
    let mut fd: libc::c_int = -1;
    let mut len = mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: the descriptor is live for this call and `fd`/`len` describe a writable `c_int`.
    let status = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERPIDFD,
            (&raw mut fd).cast(),
            &raw mut len,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful SO_PEERPIDFD returns a new descriptor owned by the caller.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The pid a pidfd refers to, `None` once that process has exited (the kernel then reports -1) or
/// when the descriptor's information cannot be read.
pub fn pidfd_pid(pidfd: &OwnedFd) -> Option<u32> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd())).ok()?;
    let pid: i64 = info
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))?
        .trim()
        .parse()
        .ok()?;
    u32::try_from(pid).ok().filter(|pid| *pid > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_peer_pidfd_names_the_connected_process_and_only_that_one() {
        let (left, _right) = UnixStream::pair().unwrap();
        // Both ends were made by this process, so the peer is this process.
        let Ok(pidfd) = unix_peer_pidfd(&left) else {
            // A kernel without SO_PEERPIDFD is the documented fallback; nothing to assert.
            return;
        };
        assert_eq!(pidfd_pid(&pidfd), Some(std::process::id()));
        // A pidfd of a process that has exited names nobody, never a successor of the number.
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let held = crate::syscall::pidfd_open(child.id()).unwrap();
        assert_eq!(pidfd_pid(&held), Some(child.id()));
        child.wait().unwrap();
        assert_eq!(pidfd_pid(&held), None);
    }
}
