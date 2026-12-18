//! Discovery of the one AMD GPU and the software identity beside it (split out of `gpu_qualification`).

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use super::gpu_qualification::read;

/// The sysfs `device` directory of the one AMD GPU in `drm_root`. More than one, or none, is `None`: an
/// ambiguous device is never qualified by guesswork.
pub fn sole_amd_device(drm_root: &Path) -> Option<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(drm_root).ok()?.flatten() {
        // Entries such as `version`, `renderD128` or `card1-DP-1` are not cards: skip them, never give up.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(digits) = name.strip_prefix("card") else {
            continue;
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let device = entry.path().join("device");
        if read(&device.join("vendor")).as_deref() == Some("0x1002")
            && device.join("power_dpm_force_performance_level").exists()
        {
            found.push(device);
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

/// The PCI address of the sole AMD GPU, so PCIe errors are attributed to it.
pub fn sole_amd_bdf() -> Option<String> {
    let device = std::fs::canonicalize(sole_amd_device(Path::new("/sys/class/drm"))?).ok()?;
    Some(device.file_name()?.to_string_lossy().into_owned())
}

/// The software identity read now (never cached: a driver swapped under a running process is a change).
pub fn software_identity() -> BTreeMap<String, String> {
    let mut software = BTreeMap::new();
    if let Ok(path) = std::fs::canonicalize("/run/opengl-driver") {
        software.insert("graphics_driver".to_owned(), path.display().to_string());
    }
    software
}
