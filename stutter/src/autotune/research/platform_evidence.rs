//! Read-only platform evidence reported next to a GPU health inspection (A45-15). A preserved crash dump of an earlier
//! boot is evidence that a platform interruption happened; it is reported, never turned into a blanket block, and it
//! never stands in for the owner's decision about the platform. Kernel taint or a corrected error is not a fatal
//! condition and is not read here.

use std::path::Path;

use serde::Serialize;

/// Where systemd-pstore archives the crash dumps it finds after a boot.
pub const PSTORE_ARCHIVE: &str = "/var/lib/systemd/pstore";

/// The kernel journal's readable span: how many boots it lists and when its oldest kernel entry is. A window that
/// starts before `earliest_unix` was not searched, whatever a quiet search of it says.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct JournalCoverage {
    pub boots: u32,
    pub earliest_unix: u64,
    /// The oldest entry came from output that was cut at the read bound, so there may be more of the journal.
    pub truncated: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PlatformEvidence {
    /// How many boots left a preserved pstore archive (one directory each); `None` when the archive cannot be read, which
    /// is not the same as none.
    pub preserved_crash_archives: Option<u32>,
    /// The kernel's machine-check events across boots, classified; `None` when they could not be read.
    pub machine_checks: Option<super::machine_check::MachineChecks>,
    /// The span of the kernel journal that was readable when this report was made, so a quiet search is read against it.
    pub journal_coverage: Option<JournalCoverage>,
}

impl PlatformEvidence {
    pub fn observe() -> Self {
        Self::observe_at(Path::new(PSTORE_ARCHIVE))
    }

    pub fn observe_at(archive: &Path) -> Self {
        let count = match std::fs::read_dir(archive) {
            Ok(entries) => Some(
                entries
                    .flatten()
                    .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                    .count()
                    .min(u32::MAX as usize) as u32,
            ),
            // No archive directory at all means nothing was ever preserved; any other failure is unknown.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(0),
            Err(_) => None,
        };
        Self {
            preserved_crash_archives: count,
            machine_checks: None,
            journal_coverage: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserved_archives_are_counted_and_an_unreadable_one_is_unknown_not_zero() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            PlatformEvidence::observe_at(&dir.path().join("none")).preserved_crash_archives,
            Some(0)
        );
        assert_eq!(
            PlatformEvidence::observe_at(dir.path()).preserved_crash_archives,
            Some(0)
        );
        std::fs::create_dir(dir.path().join("1797169298")).unwrap();
        std::fs::write(dir.path().join("stray-file"), b"x").unwrap();
        assert_eq!(
            PlatformEvidence::observe_at(dir.path()).preserved_crash_archives,
            Some(1)
        );
        // A regular file where the archive directory should be cannot be listed.
        let file = dir.path().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(
            PlatformEvidence::observe_at(&file).preserved_crash_archives,
            None
        );
    }
}
