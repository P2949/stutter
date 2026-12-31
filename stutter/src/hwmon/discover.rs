use std::{
    fs,
    path::{Path, PathBuf},
};

use super::{
    classify::{nvidia_address_of, sole_nvidia_gpu, start_nvidia_smi_thread},
    model::{HwmonProbeReport, HwmonReader},
};

pub fn probe_hwmon_with_options(
    root_override: Option<&Path>,
    drm_card: Option<&str>,
    render_node: Option<&Path>,
) -> HwmonProbeReport {
    let mut warnings = Vec::new();
    let selected_root = if let Some(root) = root_override {
        match validate_hwmon_root_override(root) {
            Ok(root) => Some(root),
            Err(err) => {
                warnings.push(err);
                None
            }
        }
    } else if let Some(card) = drm_card {
        let root = discover_drm_hwmon_root(Path::new("/sys/class/drm"), card);
        if root.is_none() {
            warnings.push(format!("DRM card hwmon root not found: {card}"));
        }
        root
    } else if let Some(node) = render_node {
        let root = node
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|file_name| discover_drm_hwmon_root(Path::new("/sys/class/drm"), file_name));
        if root.is_none() {
            warnings.push(format!(
                "render-node hwmon root not found: {}",
                node.display()
            ));
        }
        root
    } else {
        // Only a DRM device's sensors are the GPU's: a lone CPU or disk sensor under /sys/class/hwmon is not.
        discover_hwmon_root(Path::new("/sys/class/drm"))
    };

    let nvidia_fallback_available = match selected_root.as_deref() {
        Some(root) => nvidia_address_at(root),
        None => nvidia_without_hwmon(root_override, drm_card, render_node),
    }
    .is_some();
    if selected_root.is_none() && !nvidia_fallback_available {
        warnings.push("no GPU hwmon root discovered".to_owned());
    }

    let (
        gpu_busy_available,
        vram_used_available,
        vram_total_available,
        temp_available,
        power_available,
    ) = selected_root
        .as_ref()
        .map(|root| {
            (
                root.join("device/gpu_busy_percent").exists()
                    || root.join("gpu_busy_percent").exists(),
                root.join("device/mem_info_vram_used").exists()
                    || root.join("mem_info_vram_used").exists(),
                root.join("device/mem_info_vram_total").exists()
                    || root.join("mem_info_vram_total").exists(),
                root.join("temp1_input").exists(),
                root.join("power1_average").exists(),
            )
        })
        .unwrap_or((false, false, false, false, false));

    HwmonProbeReport {
        selected_root,
        nvidia_fallback_available,
        gpu_busy_available,
        vram_used_available,
        vram_total_available,
        temp_available,
        power_available,
        warnings,
    }
}

impl HwmonReader {
    pub fn discover_with_options(
        root_override: Option<&Path>,
        drm_card: Option<&str>,
        render_node: Option<&Path>,
    ) -> Option<Self> {
        let root = if let Some(root) = root_override {
            match validate_hwmon_root_override(root) {
                Ok(root) => Some(root),
                Err(err) => {
                    log::warn!(
                        "hwmon_root_override_invalid path={} err={err}",
                        root.display()
                    );
                    None
                }
            }
        } else if let Some(card) = drm_card {
            let root = discover_drm_hwmon_root(Path::new("/sys/class/drm"), card);
            if root.is_none() {
                log::warn!("hwmon_drm_card_not_found card={card}");
            }
            root
        } else if let Some(node) = render_node {
            match node.file_name().and_then(|name| name.to_str()) {
                Some(file_name) => {
                    let root = discover_drm_hwmon_root(Path::new("/sys/class/drm"), file_name);
                    if root.is_none() {
                        log::warn!("hwmon_render_node_not_found node={}", node.display());
                    }
                    root
                }
                None => {
                    log::warn!("hwmon_render_node_invalid path={}", node.display());
                    None
                }
            }
        } else {
            discover_hwmon_root(Path::new("/sys/class/drm"))
        };

        if let Some(root) = root {
            Some(Self::from_hwmon_root_with_identity(
                root,
                drm_card.map(str::to_owned),
                render_node
                    .and_then(|node| node.file_name())
                    .and_then(|name| name.to_str())
                    .map(str::to_owned),
            ))
        } else if let Some(address) = nvidia_without_hwmon(root_override, drm_card, render_node) {
            let mut reader = Self::empty();
            reader.drm_card = drm_card.map(str::to_owned);
            reader.render_node = render_node
                .and_then(|node| node.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_owned);
            reader.nvidia_state = Some(start_nvidia_smi_thread(address));
            Some(reader)
        } else {
            None
        }
    }

    pub(super) fn empty() -> Self {
        Self {
            drm_card: None,
            render_node: None,
            gpu_busy: None,
            vram_used: None,
            vram_total: None,
            freq1_input: None,
            freq1_is_mhz: false,
            freq2_input: None,
            temp1_input: None,
            power1_average: None,
            buf: String::with_capacity(32),
            nvidia_state: None,
        }
    }

    pub(super) fn from_hwmon_root_with_identity(
        root: PathBuf,
        drm_card: Option<String>,
        render_node: Option<String>,
    ) -> Self {
        let (freq1_input, freq1_is_mhz) = if let Ok(f) = fs::File::open(root.join("freq1_input")) {
            (Some(f), false)
        } else if let Ok(f) = fs::File::open(root.join("device/tile0/gt0/freq0/cur_freq_mhz")) {
            (Some(f), true)
        } else {
            (None, false)
        };

        let mut reader = Self {
            drm_card,
            render_node,
            gpu_busy: fs::File::open(root.join("device/gpu_busy_percent"))
                .or_else(|_| fs::File::open(root.join("gpu_busy_percent")))
                .ok(),
            vram_used: fs::File::open(root.join("device/mem_info_vram_used"))
                .or_else(|_| fs::File::open(root.join("mem_info_vram_used")))
                .ok(),
            vram_total: fs::File::open(root.join("device/mem_info_vram_total"))
                .or_else(|_| fs::File::open(root.join("mem_info_vram_total")))
                .ok(),
            freq1_input,
            freq1_is_mhz,
            freq2_input: fs::File::open(root.join("freq2_input")).ok(),
            temp1_input: fs::File::open(root.join("temp1_input")).ok(),
            power1_average: fs::File::open(root.join("power1_average")).ok(),
            buf: String::with_capacity(32),
            nvidia_state: None,
        };

        if reader.gpu_busy.is_none()
            && let Some(address) = nvidia_address_at(&root)
        {
            reader.nvidia_state = Some(start_nvidia_smi_thread(address));
        }

        reader
    }
}

/// The GPU sensor directory when exactly one device has one. With several there is no telling which
/// the game uses, so none is chosen; a card or render node has to be named.
/// The NVIDIA device whose sensors `root` holds, if that is what it is.
fn nvidia_address_at(root: &Path) -> Option<String> {
    nvidia_address_of(&root.join("device")).or_else(|| nvidia_address_of(root))
}

fn nvidia_without_hwmon(
    root_override: Option<&Path>,
    drm_card: Option<&str>,
    render_node: Option<&Path>,
) -> Option<String> {
    // A sensor directory the user named and that was refused is not replaced by another device.
    if root_override.is_some() {
        return None;
    }
    let named = drm_card.or_else(|| render_node?.file_name()?.to_str());
    nvidia_fallback_address(
        Path::new("/sys/class/drm"),
        Path::new("/sys/bus/pci/devices"),
        named,
    )
}

/// Which NVIDIA device may stand in when no hwmon directory was selected: the named one if it is
/// NVIDIA, or else the only one, and only while no other card offers sensors to choose from.
pub(super) fn nvidia_fallback_address(
    drm_root: &Path,
    pci_root: &Path,
    named: Option<&str>,
) -> Option<String> {
    match named {
        Some(name) if name.contains('/') => None,
        Some(name) => nvidia_address_of(&drm_root.join(name).join("device")),
        None if sensor_directories(drm_root).is_empty() => sole_nvidia_gpu(pci_root),
        None => None,
    }
}

pub(super) fn discover_hwmon_root(root: &Path) -> Option<PathBuf> {
    let found = sensor_directories(root);
    (found.len() == 1)
        .then(|| found.into_values().next())
        .flatten()
}

/// Every sensor directory under `root`, one for each device however many names lead to it.
fn sensor_directories(root: &Path) -> std::collections::BTreeMap<PathBuf, PathBuf> {
    let mut found = std::collections::BTreeMap::new();
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let path = entry.path();
        let sensors = first_hwmon_child(&path.join("device/hwmon")).or_else(|| {
            (path.join("gpu_busy_percent").exists() || path.join("temp1_input").exists())
                .then(|| path.clone())
        });
        if let Some(sensors) = sensors {
            // A card and its render node lead to the same directory.
            let real = fs::canonicalize(&sensors).unwrap_or_else(|_| sensors.clone());
            found.entry(real).or_insert(sensors);
        }
    }
    found
}

pub(super) fn discover_drm_hwmon_root(drm_root: &Path, drm_name: &str) -> Option<PathBuf> {
    if drm_name.is_empty() || drm_name.contains('/') {
        return None;
    }

    let drm_path = drm_root.join(drm_name);
    first_hwmon_child(&drm_path.join("device/hwmon"))
        .or_else(|| first_hwmon_child(&drm_path.join("hwmon")))
        .or_else(|| sensor_root(&drm_path.join("device")))
        .or_else(|| sensor_root(&drm_path))
}

fn sensor_root(path: &Path) -> Option<PathBuf> {
    has_supported_hwmon_sensor_file(path).then(|| path.to_path_buf())
}

fn validate_hwmon_root_override(root: &Path) -> Result<PathBuf, String> {
    let metadata = fs::metadata(root).map_err(|err| {
        format!(
            "hwmon root override not accessible: {}: {err}",
            root.display()
        )
    })?;

    if !metadata.is_dir() {
        return Err(format!(
            "hwmon root override is not a hwmon directory: {} is not a directory",
            root.display()
        ));
    }

    if !has_supported_hwmon_sensor_file(root) {
        return Err(format!(
            "hwmon root override is not a hwmon directory: {} has no supported sensor files",
            root.display()
        ));
    }

    Ok(root.to_path_buf())
}

fn has_supported_hwmon_sensor_file(root: &Path) -> bool {
    [
        "device/gpu_busy_percent",
        "gpu_busy_percent",
        "device/mem_info_vram_used",
        "mem_info_vram_used",
        "device/mem_info_vram_total",
        "mem_info_vram_total",
        "freq1_input",
        "device/tile0/gt0/freq0/cur_freq_mhz",
        "freq2_input",
        "temp1_input",
        "power1_average",
    ]
    .iter()
    .any(|relative| root.join(relative).exists())
}

fn first_hwmon_child(path: &Path) -> Option<PathBuf> {
    fs::read_dir(path)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join("temp1_input").exists() || path.join("power1_average").exists())
}

#[cfg(test)]
mod unique_device_tests {
    use super::*;

    fn card(root: &Path, name: &str) -> PathBuf {
        let sensors = root.join(name).join("device/hwmon/hwmon0");
        fs::create_dir_all(&sensors).unwrap();
        fs::write(sensors.join("temp1_input"), "40000\n").unwrap();
        sensors
    }

    #[test]
    fn a_sensor_is_chosen_only_when_one_device_has_it() {
        let root = tempfile::tempdir().unwrap();
        let first = card(root.path(), "card0");
        std::os::unix::fs::symlink(root.path().join("card0"), root.path().join("renderD128"))
            .unwrap();
        let chosen = discover_hwmon_root(root.path()).unwrap();
        assert_eq!(
            fs::canonicalize(chosen).unwrap(),
            fs::canonicalize(first).unwrap()
        );

        card(root.path(), "card1");
        assert_eq!(discover_hwmon_root(root.path()), None);
    }

    #[test]
    fn a_named_card_binds_to_its_own_sensors_and_an_unknown_or_unsafe_name_binds_to_none() {
        let root = tempfile::tempdir().unwrap();
        let first = card(root.path(), "card0");
        let second = card(root.path(), "card1");
        assert_eq!(discover_drm_hwmon_root(root.path(), "card0"), Some(first));
        assert_eq!(discover_drm_hwmon_root(root.path(), "card1"), Some(second));
        for name in ["card7", "", "../card0", "card0/device"] {
            assert_eq!(discover_drm_hwmon_root(root.path(), name), None, "{name:?}");
        }
    }
}
