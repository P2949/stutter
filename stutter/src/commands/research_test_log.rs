//! Reading the small operator-supplied files the research commands take (the `cargo test` log
//! of `research fault-fixtures`, the intent of `research intent`): a regular file of bounded
//! size, opened without ever waiting on a writer.

use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::Path};

const MAX_LOG: u64 = 32 * 1024 * 1024;
pub(super) const MAX_INTENT: u64 = 16 * 1024;

/// The contents of the regular file at `path`, which may be at most `max` bytes. A named pipe
/// would block an ordinary open until something wrote to it, and a link could point anywhere:
/// neither is read.
pub(super) fn read_bounded(path: &Path, max: u64) -> anyhow::Result<Vec<u8>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.len() <= max,
        "{} must be a regular file of at most {max} bytes",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(max + 1).read_to_end(&mut bytes)?;
    anyhow::ensure!(
        bytes.len() as u64 <= max,
        "{} grew past {max} bytes",
        path.display()
    );
    Ok(bytes)
}

pub(super) fn read_test_log(path: &Path) -> anyhow::Result<String> {
    Ok(String::from_utf8(read_bounded(path, MAX_LOG)?)?)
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

    #[test]
    fn an_intent_over_its_bound_is_refused_and_one_at_the_bound_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let at = dir.path().join("at");
        std::fs::write(&at, vec![b' '; MAX_INTENT as usize]).unwrap();
        assert_eq!(
            read_bounded(&at, MAX_INTENT).unwrap().len(),
            MAX_INTENT as usize
        );
        let over = dir.path().join("over");
        std::fs::write(&over, vec![b' '; MAX_INTENT as usize + 1]).unwrap();
        assert!(read_bounded(&over, MAX_INTENT).is_err());
    }
}
