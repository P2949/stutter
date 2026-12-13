//! A bounded read of one regular file by its opened descriptor (A45-06).
use std::path::Path;

/// Why a bounded read of a regular file did not return its bytes.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BoundedRead {
    /// A symlink, FIFO, directory, device or a file over the bound.
    NotRegular,
    Unreadable,
}

/// The bytes of a regular file of at most `max`, decided on the opened descriptor (never on a path checked earlier),
/// without following a final symlink or blocking on a FIFO, and never allocating or reading past the bound. `None`: the
/// file does not exist.
pub(super) fn read_regular_bounded(path: &Path, max: u64) -> Result<Option<Vec<u8>>, BoundedRead> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // A symlink as the final component is refused by O_NOFOLLOW (ELOOP): not a regular file.
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Err(BoundedRead::NotRegular);
        }
        Err(_) => return Err(BoundedRead::Unreadable),
    };
    let meta = file.metadata().map_err(|_| BoundedRead::Unreadable)?;
    if !meta.is_file() || meta.len() > max {
        return Err(BoundedRead::NotRegular);
    }
    let mut bytes = Vec::new();
    file.take(max + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| BoundedRead::Unreadable)?;
    if bytes.len() as u64 > max {
        return Err(BoundedRead::NotRegular);
    }
    Ok(Some(bytes))
}
