//! What is installed beside the game's executable: every file, and the depots Steam says are installed. A mod, a
//! removed or added DLC, or a hand-edited archive changes it (PLAN.md P3: freeze mod/DLC state).

use std::{collections::BTreeMap, os::unix::fs::MetadataExt, path::Path};

use super::vdf::VdfValue;

/// Far above the unmodded game (189 files); a tree larger than this is refused, not sampled.
const MAX_ENTRIES: usize = 50_000;
const MAX_DEPTH: usize = 16;

/// Files the game or its graphics layers rewrite while running; their content is not an installed mod or DLC.
fn written_at_runtime(name: &str) -> bool {
    name.starts_with("vkd3d-proton.cache")
        || name.ends_with(".dxvk-cache")
        || name.ends_with(".log")
}

/// Identified by path, size and modification time: hashing tens of gigabytes before every attempt is not practical, and
/// every ordinary way of installing or changing a mod or DLC moves one of the three. Symbolic links are refused, since
/// what they point at could change unseen.
pub(super) fn fingerprint(
    installation: &Path,
    manifest_root: &BTreeMap<String, VdfValue>,
) -> anyhow::Result<String> {
    let mut lines = depots(manifest_root)?;
    let mut pending = vec![(installation.to_path_buf(), 0)];
    while let Some((directory, depth)) = pending.pop() {
        anyhow::ensure!(depth <= MAX_DEPTH, "game installation is nested too deeply");
        for entry in std::fs::read_dir(&directory)? {
            let entry = entry?;
            // A runtime cache may be renamed away mid-walk, so it is passed over before it is looked at.
            if entry.file_type().is_ok_and(|kind| kind.is_file())
                && written_at_runtime(&entry.file_name().to_string_lossy())
            {
                continue;
            }
            let path = entry.path();
            let metadata = std::fs::symlink_metadata(&path)?;
            anyhow::ensure!(
                !metadata.file_type().is_symlink(),
                "symbolic link inside the game installation"
            );
            if metadata.is_dir() {
                pending.push((path, depth + 1));
                continue;
            }
            let relative = path.strip_prefix(installation)?;
            lines.push(format!(
                "file\0{}\0{}\0{}\0{}",
                relative.display(),
                metadata.len(),
                metadata.mtime(),
                metadata.mtime_nsec()
            ));
            anyhow::ensure!(lines.len() <= MAX_ENTRIES, "game installation is too large");
        }
    }
    lines.sort_unstable();
    Ok(stutter_core::hash::sha256_hex(lines.join("\n").as_bytes()))
}

/// `InstalledDepots`: the content and DLC depots, each with the manifest of the version installed where Steam
/// records one.
fn depots(manifest_root: &BTreeMap<String, VdfValue>) -> anyhow::Result<Vec<String>> {
    let Some(installed) = manifest_root.get("installeddepots") else {
        return Ok(Vec::new());
    };
    let installed = installed
        .object()
        .ok_or_else(|| anyhow::anyhow!("InstalledDepots is not an object"))?;
    Ok(installed
        .iter()
        .map(|(depot, fields)| {
            let manifest = fields
                .object()
                .and_then(|fields| fields.get("manifest"))
                .and_then(VdfValue::string)
                .unwrap_or_default();
            format!("depot\0{depot}\0{manifest}")
        })
        .collect())
}

#[cfg(test)]
#[path = "game_content_tests.rs"]
mod tests;
