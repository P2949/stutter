//! Safe wrappers for the few libc calls the development tooling makes.
use std::{
    ffi::CStr,
    fs::File,
    io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::process::CommandExt,
    },
    process::Command,
};

fn check(result: libc::c_long) -> io::Result<libc::c_long> {
    if result < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(result)
    }
}

fn check_int(result: libc::c_int) -> io::Result<libc::c_int> {
    check(libc::c_long::from(result))?;
    Ok(result)
}

pub(crate) fn effective_uid() -> u32 {
    // SAFETY: geteuid takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// `renameat2` with `flags` on two paths relative to the working directory.
pub(crate) fn rename_with(from: &CStr, to: &CStr, flags: libc::c_uint) -> io::Result<()> {
    // SAFETY: both paths are NUL terminated and outlive the call.
    check_int(unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            flags,
        )
    })
    .map(drop)
}

pub(crate) fn signal_process(pid: u32, signal: i32) {
    // SAFETY: kill takes no pointers; a failure leaves nothing to undo.
    unsafe { libc::kill(pid as i32, signal) };
}

pub(crate) fn signal_group(group: i32, signal: i32) {
    // SAFETY: a negative pid addresses exactly that process group.
    unsafe { libc::kill(-group, signal) };
}

/// Signal 0 only probes whether the group still has a member.
pub(crate) fn group_alive(group: i32) -> bool {
    // SAFETY: signal 0 delivers nothing.
    unsafe { libc::kill(-group, 0) == 0 }
}

/// Routes SIGINT and SIGTERM to `handler`, which must only do async-signal-safe work such as
/// storing to an atomic.
pub(crate) fn on_interrupt(handler: extern "C" fn(libc::c_int)) {
    // SAFETY: handler has the signal handler ABI; callers only store to atomics in it.
    unsafe {
        libc::signal(libc::SIGINT, handler as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, handler as *const () as libc::sighandler_t);
    }
}

pub(crate) fn set_nonblocking(stream: &impl AsRawFd) -> io::Result<()> {
    let fd = stream.as_raw_fd();
    // SAFETY: the borrowed stream keeps fd open; F_GETFL takes no pointers.
    let flags = check_int(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    // SAFETY: as above; F_SETFL takes only the status flags.
    check_int(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }).map(drop)
}

/// A close-on-exec duplicate of whatever `fd` names, above the standard descriptors.
pub(crate) fn duplicate_above_standard(fd: i32) -> io::Result<File> {
    // SAFETY: fcntl fails on a descriptor that is not open.
    let copy = check_int(unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) })?;
    // SAFETY: fcntl returned a fresh descriptor, converted exactly once.
    Ok(unsafe { File::from_raw_fd(copy) })
}

/// Sends what fits without blocking and without changing the socket's flags.
pub(crate) fn send_nonblocking(socket: &File, bytes: &[u8]) -> io::Result<usize> {
    // SAFETY: the pointer and length describe `bytes`, and socket owns its descriptor.
    let sent = unsafe {
        libc::send(
            socket.as_raw_fd(),
            bytes.as_ptr().cast(),
            bytes.len(),
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    usize::try_from(sent).map_err(|_| io::Error::last_os_error())
}

pub(crate) fn pidfd_open(pid: u32) -> io::Result<OwnedFd> {
    // SAFETY: pidfd_open takes a pid and flags only.
    let fd = check(unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) })?;
    // SAFETY: a successful pidfd_open returned a fresh descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

pub(crate) fn pidfd_signal(handle: &OwnedFd, signal: i32) -> io::Result<()> {
    // SAFETY: handle is an owned process descriptor, with no siginfo and no flags.
    check(unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            handle.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    })
    .map(drop)
}

/// The child is killed when `parent` dies, and never execs if it already has.
pub(crate) fn die_with_parent(command: &mut Command, parent: i32) {
    // SAFETY: prctl and getppid are async-signal-safe and touch only integers.
    unsafe {
        command.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) == -1 {
                return Err(io::Error::last_os_error());
            }
            // The parent may have died between fork and prctl. Never exec after that race.
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            Ok(())
        });
    }
}

#[cfg(test)]
pub(crate) fn status_flags(stream: &impl AsRawFd) -> i32 {
    // SAFETY: the borrowed stream keeps fd open; F_GETFL only reads its flags.
    unsafe { libc::fcntl(stream.as_raw_fd(), libc::F_GETFL) }
}

#[cfg(test)]
pub(crate) fn pipe() -> io::Result<(File, File)> {
    let mut fds = [0; 2];
    // SAFETY: fds has space for both descriptors.
    check_int(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) })?;
    // SAFETY: pipe2 returned two distinct fresh descriptors, each converted once.
    Ok(unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) })
}
