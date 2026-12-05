//! The one process-setup system call: clearing a child's ambient capabilities before it execs.

use std::io;

/// Have the child drop every ambient capability before it execs. The controller unit holds capabilities as ambient ones
/// for its own probes; a session process, load worker or compiler it starts must inherit none of them.
pub fn without_ambient_capabilities(
    command: &mut std::process::Command,
) -> &mut std::process::Command {
    use std::os::unix::process::CommandExt;
    // SAFETY: `prctl` is async-signal-safe and changes only the forked child that is about to exec.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(
                libc::PR_CAP_AMBIENT,
                libc::PR_CAP_AMBIENT_CLEAR_ALL,
                0,
                0,
                0,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        })
    }
}

/// Enter a previously opened cgroup before any worker program can execute.
pub(crate) fn enter_cgroup_before_exec(command: &mut std::process::Command, procs: std::fs::File) {
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    // SAFETY: write is async-signal-safe. The closure owns the live descriptor
    // and writes only the kernel's self-placement value, so it cannot move another process.
    unsafe {
        command.pre_exec(move || {
            loop {
                let written = libc::write(procs.as_raw_fd(), b"0".as_ptr().cast(), 1);
                if written == 1 {
                    return Ok(());
                }
                if written >= 0 {
                    return Err(io::Error::from_raw_os_error(libc::EIO));
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::{fs::OpenOptions, process::Command};

    use super::*;

    #[test]
    fn placement_is_visible_before_exec_and_failure_prevents_exec() {
        let temp = tempfile::tempdir().unwrap();
        let marker = temp.path().join("placement");
        let target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&marker)
            .unwrap();
        let mut command = Command::new("sh");
        command.args(["-c", "test \"$(cat \"$1\")\" = 0", "sh"]);
        command.arg(&marker);
        enter_cgroup_before_exec(&mut command, target);
        assert!(command.status().unwrap().success());

        let mut rejected = Command::new("true");
        let full = OpenOptions::new().write(true).open("/dev/full").unwrap();
        enter_cgroup_before_exec(&mut rejected, full);
        assert_eq!(
            rejected.status().unwrap_err().raw_os_error(),
            Some(libc::ENOSPC)
        );
    }
}
