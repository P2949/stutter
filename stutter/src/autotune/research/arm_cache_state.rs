//! Whether the arms' own shader and media caches held anything when a study began. Recorded, never
//! judged: an empty cache on one arm and a filled one on another is not a fair comparison, and the
//! prefix cohort says nothing about it.

use std::{os::fd::AsRawFd as _, path::Path};

use super::{ProtonSource, dispatcher::ARM_CACHE_DIRS};

/// `empty`, `populated`, `mixed` (the arms differ) or `unknown` (something could not be read).
pub(super) fn state(cache_root: &Path, arms: &[ProtonSource]) -> &'static str {
    let mut seen = None;
    for arm in arms {
        let Ok(populated) = populated(&cache_root.join(arm.dir_name())) else {
            return "unknown";
        };
        if seen.is_some_and(|earlier| earlier != populated) {
            return "mixed";
        }
        seen = Some(populated);
    }
    match seen {
        Some(true) => "populated",
        Some(false) => "empty",
        None => "unknown",
    }
}

/// The record kept beside a study.
pub(super) fn record(cohort: &str, caches: &str) -> serde_json::Value {
    serde_json::json!({ "schema": 1, "cohort": cohort, "arm_caches": caches })
}

fn populated(arm: &Path) -> std::io::Result<bool> {
    let dir = match crate::syscall::open_dir_no_symlinks(arm) {
        Ok(dir) => dir,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    for name in ARM_CACHE_DIRS {
        let path = format!("/proc/self/fd/{}/{name}", dir.as_raw_fd());
        match std::fs::read_dir(path) {
            Ok(mut entries) => {
                if entries.next().transpose()?.is_some() {
                    return Ok(true);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arms_whose_caches_differ_are_recorded_as_mixed() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().canonicalize().unwrap();
        let arms = [ProtonSource::ValveStable, ProtonSource::CachyOs];
        assert_eq!(state(&path, &arms), "empty");
        let filled = path.join(arms[0].dir_name()).join("mesa");
        std::fs::create_dir_all(&filled).unwrap();
        assert_eq!(state(&path, &arms), "empty");
        std::fs::write(filled.join("index"), b"x").unwrap();
        assert_eq!(state(&path, &arms), "mixed");
        assert_eq!(state(&path, &arms[..1]), "populated");
        assert_eq!(state(&path, &[]), "unknown");
    }
}
