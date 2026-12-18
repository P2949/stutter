//! Reading the `cargo test` log that `research fault-fixtures` takes: a regular file of bounded
//! size, opened without ever waiting on a writer.

use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

const MAX_LOG: u64 = 32 * 1024 * 1024;

pub(super) fn read_test_log(path: &Path) -> anyhow::Result<String> {
    // A named pipe would block an ordinary open until something wrote to it, and a link could
    // point anywhere: neither is a log.
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.len() <= MAX_LOG,
        "test log must be a regular file of at most {MAX_LOG} bytes"
    );
    let mut log = String::new();
    file.take(MAX_LOG).read_to_string(&mut log)?;
    Ok(log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_bounded_regular_file_is_a_test_log_and_a_pipe_or_link_never_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        std::fs::write(&log, "test x ... ok\n").unwrap();
        assert_eq!(read_test_log(&log).unwrap(), "test x ... ok\n");

        let fifo = dir.path().join("fifo");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        assert!(read_test_log(&fifo).is_err());

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&log, &link).unwrap();
        assert!(read_test_log(&link).is_err());
        assert!(read_test_log(dir.path()).is_err());
    }
}
