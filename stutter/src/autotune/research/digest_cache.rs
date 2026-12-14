//! Reuse of the digest of a large file that has not changed. The research host refreshes its facts every 30 s; re-reading
//! and re-hashing the game executable and launcher each time was most of the idle CPU of the controller.
//!
//! The freshness contract: a digest is reused only for the same file (device, inode), size, modification time AND change
//! time. The change time cannot be set from user space and moves on every write, truncate, rename-over or attribute
//! change, so a file whose content differs cannot present the stamp of the one that was hashed. Anything else is read
//! and hashed in full, exactly as before. Only the digest is reused: the file-type, owner, link-count and size checks
//! still run on the freshly opened descriptor every time.

use std::{collections::HashMap, os::unix::fs::MetadataExt, sync::Mutex};

/// (device, inode, size, mtime, mtime nanoseconds, ctime, ctime nanoseconds).
type Stamp = (u64, u64, u64, i64, i64, i64, i64);

static SEEN: Mutex<Option<HashMap<&'static str, (Stamp, String)>>> = Mutex::new(None);

fn stamp(meta: &std::fs::Metadata) -> Stamp {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

/// Whether two readings are the very same file in the very same state, by exactly the stamp the digest cache keys on
/// (device, inode, size, modification and change time). The final descriptor checks of an inventory use this, so a file
/// that moved its change time between the first reading and the last cannot pass them while failing the cache.
pub(super) fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    stamp(a) == stamp(b)
}

/// The digest recorded under `slot` for a file with exactly this stamp, if any.
pub(super) fn lookup(slot: &'static str, meta: &std::fs::Metadata) -> Option<String> {
    let guard = SEEN.lock().ok()?;
    let (seen, digest) = guard.as_ref()?.get(slot)?;
    (*seen == stamp(meta)).then(|| digest.clone())
}

/// Record the digest of the file whose stamp was read BEFORE its content, so a write during the read cannot be hidden.
pub(super) fn store(slot: &'static str, before: &std::fs::Metadata, digest: &str) {
    if let Ok(mut guard) = SEEN.lock() {
        guard
            .get_or_insert_with(HashMap::new)
            .insert(slot, (stamp(before), digest.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_digest_is_reused_only_for_a_file_that_has_not_been_touched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("exe");
        std::fs::write(&path, b"MZ one").unwrap();
        let before = std::fs::metadata(&path).unwrap();
        assert_eq!(lookup("test-slot", &before), None);
        store("test-slot", &before, "digest-one");
        assert_eq!(
            lookup("test-slot", &std::fs::metadata(&path).unwrap()).as_deref(),
            Some("digest-one")
        );
        // Same size, different content: the change time moves, so the stamp no longer matches.
        std::thread::sleep(std::time::Duration::from_millis(20));
        let same_before = std::fs::metadata(&path).unwrap();
        std::fs::write(&path, b"MZ two").unwrap();
        // The final descriptor checks use the cache's own stamp, so what the cache refuses they refuse too.
        assert!(!same_file(&same_before, &std::fs::metadata(&path).unwrap()));
        assert_eq!(
            lookup("test-slot", &std::fs::metadata(&path).unwrap()),
            None
        );
    }
}
