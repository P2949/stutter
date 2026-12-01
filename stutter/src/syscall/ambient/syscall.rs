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
