//! Reading the bytes the root runner is about to install and execute.
use std::{fs, path::Path};

use stutter_core::{hash::sha256_hex, library_search_path::require_immutable_libraries};

use crate::{authorization::Denial, service::failure};

/// The authorized bytes of `what`: they match the root authorization, and, being about to run as
/// root, take no library from a place an account could create.
pub(crate) fn read_authorized(path: &Path, expected: &str, what: &str) -> Result<Vec<u8>, Denial> {
    let bytes = read_regular_bounded(path)
        .map_err(|error| failure(format!("service source {what}: {error}")))?;
    if sha256_hex(&bytes) != expected {
        return Err(failure(format!(
            "service source {what} differs from root authorization"
        )));
    }
    require_immutable_libraries(&bytes)
        .map_err(|reason| failure(format!("service source {what}: {reason}")))?;
    Ok(bytes)
}

/// The most a service source file may be (a release binary or unit text), so a hostile or wrong path cannot exhaust memory.
const MAX_SOURCE_BYTES: u64 = 512 * 1024 * 1024;

/// Read a regular file without following a FIFO or device into a blocking or unbounded read.
pub(crate) fn read_regular_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    use std::{io::Read as _, os::unix::fs::OpenOptionsExt as _};
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() > MAX_SOURCE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "service source is not a regular file within the size bound",
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(metadata.len()).unwrap_or(0));
    file.take(MAX_SOURCE_BYTES + 1).read_to_end(&mut bytes)?;
    if u64::try_from(bytes.len()).is_ok_and(|len| len > MAX_SOURCE_BYTES) {
        return Err(std::io::Error::other(
            "service source grew past the size bound",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An authorized digest does not make a binary that loads mutable code safe to run as root.
    #[test]
    fn authorized_bytes_that_could_load_mutable_libraries_are_refused() {
        let file = std::env::temp_dir().join(format!("stutter-vr-elf-{}", std::process::id()));
        // An ELF file whose library locations cannot be established.
        let bytes = b"\x7fELF\x02\x01";
        fs::write(&file, bytes).unwrap();
        let refused = read_authorized(&file, &sha256_hex(bytes), "xtask");
        fs::remove_file(&file).unwrap();
        assert!(refused.unwrap_err().1.contains("truncated"));
    }
}
