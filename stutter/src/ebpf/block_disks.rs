//! Disks whose requests cannot be attributed to the thread that submitted them.
//!
//! A request-based device-mapper disk, such as a multipath disk, issues clones of its requests on the disks under
//! it without allocating them there, so no `block_getrq` names them.

use std::{fs, path::Path};

use anyhow::Context;

/// The first request-based device-mapper disk under `class_block`: such a disk has its own hardware queues, which a
/// bio-based one, such as a linear or encrypted volume, has not.
pub(crate) fn request_based_dm(class_block: &Path) -> anyhow::Result<Option<String>> {
    let mut found = Vec::new();
    for entry in
        fs::read_dir(class_block).with_context(|| format!("listing {}", class_block.display()))?
    {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("dm-") && entry.path().join("mq").try_exists()? {
            found.push(name);
        }
    }
    found.sort_unstable();
    Ok(found.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_device_mapper_disk_with_hardware_queues_is_named() {
        let root = tempfile::tempdir().unwrap();
        for directory in ["nvme0n1/mq", "dm-0/queue", "dm-1/queue"] {
            fs::create_dir_all(root.path().join(directory)).unwrap();
        }
        assert_eq!(request_based_dm(root.path()).unwrap(), None);

        fs::create_dir_all(root.path().join("dm-1/mq")).unwrap();
        assert_eq!(
            request_based_dm(root.path()).unwrap(),
            Some("dm-1".to_owned())
        );
        assert!(request_based_dm(&root.path().join("missing")).is_err());
    }
}
