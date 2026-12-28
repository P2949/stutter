//! Safe wrappers for the descriptor, signal and pre-exec calls the runner makes outside `sys`.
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

use crate::{
    credentials::{CapabilitySet, Identity},
    sys,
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

/// `openat`, returning an owned file. `mode` applies only when `flags` creates one.
pub(crate) fn open_at(directory: &File, name: &CStr, flags: i32, mode: u32) -> io::Result<File> {
    // SAFETY: directory is an open descriptor and name is NUL terminated.
    let fd = check_int(unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, mode) })?;
    // SAFETY: openat returned a fresh descriptor, converted exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(crate) fn mkdir_at(directory: &File, name: &CStr, mode: u32) -> io::Result<()> {
    // SAFETY: directory is an open descriptor and name is NUL terminated.
    check_int(unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), mode) }).map(drop)
}

pub(crate) fn change_owner(file: &File, uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: file owns an open descriptor.
    check_int(unsafe { libc::fchown(file.as_raw_fd(), uid, gid) }).map(drop)
}

pub(crate) fn change_mode(file: &File, mode: u32) -> io::Result<()> {
    // SAFETY: file owns an open descriptor.
    check_int(unsafe { libc::fchmod(file.as_raw_fd(), mode) }).map(drop)
}

pub(crate) fn unlink_at(directory: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: directory is an open descriptor and name is NUL terminated.
    check_int(unsafe { libc::unlinkat(directory.as_raw_fd(), name.as_ptr(), 0) }).map(drop)
}

/// Renames within one pinned directory, replacing an existing final entry without following it.
pub(crate) fn rename_at(directory: &File, from: &CStr, to: &CStr) -> io::Result<()> {
    let fd = directory.as_raw_fd();
    // SAFETY: fd is open and both names are NUL terminated.
    check_int(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) }).map(drop)
}

pub(crate) fn symlink_at(target: &CStr, directory: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: directory is open and both strings are NUL terminated.
    check_int(unsafe { libc::symlinkat(target.as_ptr(), directory.as_raw_fd(), name.as_ptr()) })
        .map(drop)
}

pub(crate) fn rename_no_replace(from: &CStr, to: &CStr) -> io::Result<()> {
    // SAFETY: both paths are NUL terminated and outlive the call.
    check_int(unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    })
    .map(drop)
}

/// The descriptor flags of `fd`; fails when it is not open.
pub(crate) fn descriptor_flags(fd: i32) -> io::Result<i32> {
    // SAFETY: F_GETFD only reads the flags of whatever fd names, and fails on a closed one.
    check_int(unsafe { libc::fcntl(fd, libc::F_GETFD) })
}

pub(crate) fn set_nonblocking(stream: &impl AsRawFd) -> io::Result<()> {
    let fd = stream.as_raw_fd();
    // SAFETY: the borrowed stream keeps fd open; F_GETFL takes no pointers.
    let flags = check_int(unsafe { libc::fcntl(fd, libc::F_GETFL) })?;
    // SAFETY: as above; F_SETFL takes only the status flags.
    check_int(unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) }).map(drop)
}

/// A close-on-exec duplicate of `file` numbered above the standard descriptors.
pub(crate) fn duplicate_above_standard(file: &File) -> io::Result<File> {
    // SAFETY: file owns an open descriptor.
    let fd = check_int(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 10) })?;
    // SAFETY: fcntl returned a fresh descriptor, converted exactly once.
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(crate) fn is_cgroup2(file: &File) -> io::Result<bool> {
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: file owns a valid fd and stat points to enough writable storage.
    check_int(unsafe { libc::fstatfs(file.as_raw_fd(), stat.as_mut_ptr()) })?;
    // SAFETY: successful fstatfs initialized stat.
    Ok(unsafe { stat.assume_init() }.f_type == libc::CGROUP2_SUPER_MAGIC)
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

/// Makes `source` descriptor 3 of the child, surviving exec. The caller keeps `source` open
/// until the child has been spawned.
pub(crate) fn inherit_as_fd_three(command: &mut Command, source: &impl AsRawFd) {
    let fd = source.as_raw_fd();
    // SAFETY: only async-signal-safe calls on an integer descriptor run between fork and exec.
    unsafe {
        command.pre_exec(move || {
            if libc::dup2(fd, 3) == -1 || libc::fcntl(3, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Moves the child into the cgroup whose open `cgroup.procs` is given, before it execs.
pub(crate) fn join_open_cgroup_on_exec(command: &mut Command, procs: File) {
    // SAFETY: the command owns procs through spawn; only a write occurs in the hook.
    unsafe {
        command.pre_exec(move || {
            if libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

pub(crate) fn pin_realtime_on_exec(command: &mut Command, cpu: u32, priority: i32) {
    // SAFETY: both calls are raw syscalls on stack data.
    unsafe {
        command.pre_exec(move || {
            sys::pin_to_cpu(cpu)?;
            sys::set_fifo_priority(priority)
        });
    }
}

/// Joins `attach`, when given, then drops the child to `identity` and `capabilities`.
pub(crate) fn restrict_on_exec(
    command: &mut Command,
    attach: Option<std::ffi::CString>,
    identity: Option<Identity>,
    capabilities: CapabilitySet,
) {
    // SAFETY: the hook makes raw syscalls on data prepared before the fork.
    unsafe {
        command.pre_exec(move || {
            if let Some(path) = &attach {
                sys::join_cgroup(path)?;
            }
            crate::credentials::apply_to_current_process(identity, capabilities)
        });
    }
}
