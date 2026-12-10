//! Directory-relative atomic rename wrappers.

use std::{io, os::fd::AsRawFd};

/// Atomically rename within one open directory, failing if the target exists.
pub fn rename_noreplace_at(
    dir: std::os::fd::BorrowedFd<'_>,
    from: &str,
    to: &str,
) -> io::Result<()> {
    let invalid = |_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL");
    let from = std::ffi::CString::new(from).map_err(invalid)?;
    let to = std::ffi::CString::new(to).map_err(invalid)?;
    // SAFETY: both names are NUL-terminated and relative to the same live directory descriptor.
    let rc = unsafe {
        libc::renameat2(
            dir.as_raw_fd(),
            from.as_ptr(),
            dir.as_raw_fd(),
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Atomically replace one entry with another within a pinned directory.
pub fn rename_replace_at(dir: std::os::fd::BorrowedFd<'_>, from: &str, to: &str) -> io::Result<()> {
    let invalid = |_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL");
    let from = std::ffi::CString::new(from).map_err(invalid)?;
    let to = std::ffi::CString::new(to).map_err(invalid)?;
    // SAFETY: both names are NUL-terminated and relative to the same live directory descriptor.
    if unsafe { libc::renameat(dir.as_raw_fd(), from.as_ptr(), dir.as_raw_fd(), to.as_ptr()) } == 0
    {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
