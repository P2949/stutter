//! The one way a MangoHud log is opened and read line by line (PLAN T-08). A log is a regular file named directly: a
//! symlink is refused, a FIFO cannot block the reader, and neither a line nor a whole log may grow without bound.

use std::{
    fs::{File, OpenOptions},
    io::{self, BufRead, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// Longest line a reader keeps; a longer one is consumed and treated as malformed.
pub(super) const MAX_LINE_BYTES: usize = 4096;
/// Largest log read back whole.
pub(super) const MAX_LOG_BYTES: u64 = 256 * 1024 * 1024;
/// How far into a log the frame header is looked for.
pub(super) const MAX_HEADER_BYTES: u64 = 64 * 1024;

/// Opens a log that is a regular file named directly, without following a symlink or waiting on a FIFO.
pub(crate) fn open_regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "a log must be a regular file",
        ));
    }
    Ok(file)
}

pub(super) fn open_log(path: &Path) -> io::Result<File> {
    let file = open_regular(path)?;
    if file.metadata()?.len() > MAX_LOG_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the MangoHud log is larger than the read limit",
        ));
    }
    Ok(file)
}

/// Reads the next line into `line` and returns how many bytes it consumed (0 at the end). A line over the limit is
/// consumed whole and left empty.
pub(super) fn read_bounded_line(reader: &mut impl BufRead, line: &mut String) -> io::Result<usize> {
    line.clear();
    let mut bytes = Vec::new();
    let limit = MAX_LINE_BYTES as u64 + 1;
    let mut consumed = reader.by_ref().take(limit).read_until(b'\n', &mut bytes)?;
    if bytes.len() <= MAX_LINE_BYTES {
        line.push_str(&String::from_utf8_lossy(&bytes));
        return Ok(consumed);
    }
    while bytes.last() != Some(&b'\n') {
        bytes.clear();
        let more = reader.by_ref().take(limit).read_until(b'\n', &mut bytes)?;
        if more == 0 {
            break;
        }
        consumed += more;
    }
    Ok(consumed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_symlink_a_fifo_and_a_directory_are_not_logs() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real.csv");
        std::fs::write(&real, "x\n").unwrap();
        assert!(open_log(&real).is_ok());
        let link = dir.path().join("link.csv");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(open_log(&link).is_err());
        let fifo = dir.path().join("fifo.csv");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        // Opening returns at once with no writer, and the FIFO is refused.
        assert!(open_log(&fifo).is_err());
        assert!(open_log(dir.path()).is_err());
    }

    #[test]
    fn an_over_long_line_is_consumed_and_the_next_one_survives() {
        let text = format!(
            "{}\nkept\n{}",
            "x".repeat(3 * MAX_LINE_BYTES),
            "y".repeat(9000)
        );
        let mut reader = io::Cursor::new(text.as_bytes());
        let mut line = String::new();
        let mut total = 0;
        total += read_bounded_line(&mut reader, &mut line).unwrap();
        assert!(line.is_empty());
        total += read_bounded_line(&mut reader, &mut line).unwrap();
        assert_eq!(line, "kept\n");
        total += read_bounded_line(&mut reader, &mut line).unwrap();
        assert!(line.is_empty());
        assert_eq!(read_bounded_line(&mut reader, &mut line).unwrap(), 0);
        assert_eq!(total, text.len());
    }
}
