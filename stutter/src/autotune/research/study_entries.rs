//! What is under a campaign's `studies/` directory (RC-8).
use std::{fs::File, os::fd::AsRawFd};

/// The most entries a campaign's `studies/` may hold.
const MAX_ENTRIES: usize = 4_096;

/// The names under `studies` that are, or could be, child studies, sorted. A regular file or symlink under a name no
/// study carries is provably not one: it is reported and left where it is. Anything else must be a directory, which
/// the caller then holds to what a study must be.
pub(crate) fn study_names(studies: &File) -> anyhow::Result<Vec<String>> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{}", studies.as_raw_fd()))? {
        anyhow::ensure!(entries.len() < MAX_ENTRIES, "too many studies to verify");
        entries.push(entry?);
    }
    let mut names = Vec::new();
    for entry in entries {
        // The type of the entry itself: a symlink is never followed.
        let kind = entry.file_type()?;
        let name = entry.file_name();
        let shown: String = name
            .to_string_lossy()
            .chars()
            .take(64)
            .flat_map(char::escape_default)
            .collect();
        let name = name.to_str();
        if (kind.is_file() || kind.is_symlink()) && !name.is_some_and(is_study_name) {
            log::warn!("a studies entry that is not a study was left in place: {shown}");
            continue;
        }
        anyhow::ensure!(
            kind.is_dir(),
            "a studies entry cannot be classified: {shown}"
        );
        let name =
            name.ok_or_else(|| anyhow::anyhow!("a child study has an unreadable name: {shown}"))?;
        names.push(name.to_owned());
    }
    names.sort_unstable();
    Ok(names)
}

/// A child study's directory is named by the first 16 hex digits of its digest.
fn is_study_name(name: &str) -> bool {
    name.len() == 16 && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use super::*;

    const STUDY: &str = "0123456789abcdef";

    fn names(dir: &std::path::Path) -> anyhow::Result<Vec<String>> {
        study_names(&File::open(dir).unwrap())
    }

    #[test]
    fn a_stray_file_or_link_is_left_and_a_study_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(STUDY)).unwrap();
        fs::write(dir.path().join("notes.txt"), "x").unwrap();
        symlink("/nonexistent", dir.path().join("latest")).unwrap();
        assert_eq!(names(dir.path()).unwrap(), [STUDY]);
        assert!(dir.path().join("notes.txt").exists());
    }

    #[test]
    fn what_could_be_a_study_and_is_not_a_directory_is_refused_by_name() {
        for link in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(STUDY);
            if link {
                symlink("/tmp", path).unwrap();
            } else {
                fs::write(path, "x").unwrap();
            }
            let error = names(dir.path()).unwrap_err().to_string();
            assert!(error.contains(STUDY), "{error}");
        }
    }

    #[test]
    fn more_entries_than_the_bound_are_refused_whatever_they_are() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..MAX_ENTRIES {
            fs::write(dir.path().join(format!("stray-{index}")), "").unwrap();
        }
        assert!(names(dir.path()).unwrap().is_empty());
        fs::write(dir.path().join("one-more"), "").unwrap();
        assert!(names(dir.path()).is_err());
    }
}
