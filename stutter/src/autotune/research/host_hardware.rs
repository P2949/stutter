//! The hardware and kernel a campaign ran on (PLAN G0: owner, boot, GPU and session receipt; P2: wrong
//! GPU or graphics stack). The intent freezes the boot, the game and the Proton builds, but a result is
//! only comparable across the campaign if the kernel, the CPU topology and the GPU and its driver were
//! the same throughout. The production host records this read-only identity before any launch, and
//! verification takes it again and names the first part that differs. It reads `/proc` and `/sys` only
//! and records no serial numbers, paths or addresses.

use std::{
    collections::BTreeMap,
    fs::File,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::report_store::{read_private, write_new};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    pub vendor: String,
    pub device: String,
    pub driver: String,
    /// The card's firmware image, where the driver reports one (absent from older records).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vbios: Option<String>,
    /// Subsystem vendor, subsystem device and revision, which tell boards with one chip apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
    /// Firmware versions the driver reports, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub firmware: BTreeMap<String, String>,
    /// The package of the userspace driver (Mesa, or the NVIDIA module version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub userspace: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    pub schema: u32,
    pub kernel_release: String,
    pub cpu_model: String,
    pub online_cpus: String,
    /// Whether simultaneous multithreading is active, and each logical CPU's sibling list.
    pub smt_active: Option<bool>,
    pub thread_siblings: Vec<String>,
    pub gpus: Vec<Gpu>,
}

fn text(path: &Path) -> Option<String> {
    let value = std::fs::read_to_string(path).ok()?;
    let value = value.trim();
    (!value.is_empty() && value.len() <= 256).then(|| value.to_owned())
}

/// Where the kernel's views are read from (the real `/proc` and `/sys`, or a fixture's).
pub struct Roots {
    pub proc: PathBuf,
    pub sys: PathBuf,
    /// Where the graphics drivers are installed (`/run/opengl-driver`).
    pub graphics: PathBuf,
}

impl Roots {
    pub fn system() -> Self {
        Self {
            proc: "/proc".into(),
            sys: "/sys".into(),
            graphics: "/run/opengl-driver".into(),
        }
    }
}

fn cpu_model(proc: &Path) -> Option<String> {
    std::fs::read_to_string(proc.join("cpuinfo"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("model name"))
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, name)| name.trim().chars().take(128).collect())
}

/// The sibling list of every logical CPU, in CPU order (the SMT topology).
fn siblings(sys: &Path) -> Vec<String> {
    let cpus = sys.join("devices/system/cpu");
    let mut found: Vec<(u32, String)> = std::fs::read_dir(&cpus)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let index = name.strip_prefix("cpu")?.parse::<u32>().ok()?;
            let list = text(&entry.path().join("topology/thread_siblings_list"))?;
            Some((index, list))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, list)| list).collect()
}

fn board(device: &Path) -> Option<String> {
    let part = |name: &str| text(&device.join(name));
    Some(format!(
        "{}:{}:{}",
        part("subsystem_vendor")?,
        part("subsystem_device")?,
        part("revision")?
    ))
}

fn firmware(device: &Path) -> BTreeMap<String, String> {
    std::fs::read_dir(device.join("fw_version"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.file_name().into_string().ok()?, text(&entry.path())?)))
        .collect()
}

/// For the open drivers, the store package the Vulkan driver library resolves to, without its hash; no path is kept.
fn userspace(sys: &Path, graphics: &Path, driver: &str) -> Option<String> {
    let library = match driver {
        "amdgpu" => "libvulkan_radeon.so",
        "i915" | "xe" => "libvulkan_intel.so",
        "nouveau" => "libvulkan_nouveau.so",
        "nvidia" => return text(&sys.join("module/nvidia/version")),
        _ => return None,
    };
    let resolved = std::fs::canonicalize(graphics.join("lib").join(library)).ok()?;
    let mut parts = resolved.iter().filter_map(|part| part.to_str());
    parts.find(|part| *part == "store")?;
    let (_, package) = parts.next()?.split_once('-')?;
    Some(package.to_owned())
}

/// Whether two records of a card disagree. A part that either record lacks is not compared: older records have none.
fn gpu_differs(before: &Gpu, after: &Gpu) -> bool {
    let both = |a: &Option<String>, b: &Option<String>| a.is_some() && b.is_some() && a != b;
    before.vendor != after.vendor
        || before.device != after.device
        || before.driver != after.driver
        || before.vbios != after.vbios
        || both(&before.board, &after.board)
        || both(&before.userspace, &after.userspace)
        || !before.firmware.is_empty()
            && !after.firmware.is_empty()
            && before.firmware != after.firmware
}

/// Every DRM card (not its connectors): vendor and device id, and the bound kernel driver's name.
/// A card whose identity cannot be read fails the capture: two unreadable records would compare
/// equal. A host without the DRM class has no cards.
fn gpus(sys: &Path, graphics: &Path) -> Result<Vec<Gpu>, &'static str> {
    let entries = match std::fs::read_dir(sys.join("class/drm")) {
        Ok(entries) => entries.collect::<Result<Vec<_>, _>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
    .map_err(|_| "HostHardwareUnreadable")?;
    let mut cards: Vec<(String, Gpu)> = Vec::new();
    for entry in entries {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let Some(digits) = name.strip_prefix("card") else {
            continue;
        };
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let device = entry.path().join("device");
        let driver = std::fs::read_link(device.join("driver"))
            .ok()
            .and_then(|link| Some(link.file_name()?.to_string_lossy().into_owned()))
            .ok_or("HostHardwareUnreadable")?;
        let gpu = Gpu {
            vendor: text(&device.join("vendor")).ok_or("HostHardwareUnreadable")?,
            device: text(&device.join("device")).ok_or("HostHardwareUnreadable")?,
            vbios: text(&device.join("vbios_version")),
            board: board(&device),
            firmware: firmware(&device),
            userspace: userspace(sys, graphics, &driver),
            driver,
        };
        // A driver whose userspace is known to exist and cannot be named is not an inventory without one:
        // two records lacking it would compare equal whatever had been installed between them.
        if gpu.userspace.is_none()
            && matches!(
                gpu.driver.as_str(),
                "amdgpu" | "i915" | "xe" | "nouveau" | "nvidia"
            )
        {
            return Err("HostGraphicsUserspaceUnresolved");
        }
        cards.push((name, gpu));
    }
    // A PCI display controller the kernel exposes no DRM card for is a GPU the inventory would silently lack.
    if has_display_controller_without_a_card(sys, &cards) {
        return Err("HostHardwareUnreadable");
    }
    cards.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(cards.into_iter().map(|(_, gpu)| gpu).collect())
}

/// Read the host's hardware identity.
pub fn capture(roots: &Roots) -> Result<Hardware, &'static str> {
    let kernel_release =
        text(&roots.proc.join("sys/kernel/osrelease")).ok_or("HostHardwareUnreadable")?;
    let cpu_model = cpu_model(&roots.proc).ok_or("HostHardwareUnreadable")?;
    let online_cpus =
        text(&roots.sys.join("devices/system/cpu/online")).ok_or("HostHardwareUnreadable")?;
    let thread_siblings = siblings(&roots.sys);
    if thread_siblings.is_empty() {
        return Err("HostHardwareUnreadable");
    }
    Ok(Hardware {
        schema: 1,
        kernel_release,
        cpu_model,
        online_cpus,
        smt_active: text(&roots.sys.join("devices/system/cpu/smt/active")).map(|v| v == "1"),
        thread_siblings,
        gpus: gpus(&roots.sys, &roots.graphics)?,
    })
}

/// The first part of the hardware that is not the recorded one.
pub fn compare(before: &Hardware, after: &Hardware) -> Result<(), &'static str> {
    if before.schema != 1 || after.schema != 1 {
        return Err("HostHardwareSchemaUnsupported");
    }
    if before.kernel_release != after.kernel_release {
        return Err("HostKernelChanged");
    }
    if before.cpu_model != after.cpu_model
        || before.online_cpus != after.online_cpus
        || before.smt_active != after.smt_active
        || before.thread_siblings != after.thread_siblings
    {
        return Err("HostCpuTopologyChanged");
    }
    let mut pairs = before.gpus.iter().zip(&after.gpus);
    if before.gpus.len() != after.gpus.len() || pairs.any(|(a, b)| gpu_differs(a, b)) {
        return Err("HostGpuChanged");
    }
    Ok(())
}

/// Record the identity before any launch beside the study. An existing record is kept; one that cannot
/// be made is an error, so nothing launches on hardware that was never recorded.
pub fn record_baseline(
    roots: &Roots,
    study_dir: &File,
    uid: u32,
    campaign: &str,
) -> anyhow::Result<()> {
    let file = super::report_store::baseline_name("host-hardware", campaign)?;
    if let Ok(bytes) = read_private(study_dir, &file, uid) {
        serde_json::from_slice::<Hardware>(&bytes)?;
        return Ok(());
    }
    match capture(roots) {
        Ok(hardware) => write_new(study_dir, &file, &serde_json::to_vec_pretty(&hardware)?),
        Err(unrecorded) => {
            // Said in the record itself: a later report must not take the host it finds for the one that ran.
            write_new(
                study_dir,
                &file,
                &serde_json::to_vec(&Unrecorded { unrecorded })?,
            )?;
            anyhow::bail!(unrecorded)
        }
    }
}

/// Seal the identity the campaign ended on, once, when it has a baseline to be compared with: a
/// report read later is then about the run, not about whatever the host has since become.
pub fn record_final(
    roots: &Roots,
    study_dir: &File,
    uid: u32,
    campaign: &str,
) -> anyhow::Result<()> {
    let before = super::report_store::baseline_name("host-hardware", campaign)?;
    let file = super::report_store::baseline_name("host-hardware-final", campaign)?;
    if read_private(study_dir, &before, uid).is_err() || read_private(study_dir, &file, uid).is_ok()
    {
        return Ok(());
    }
    match capture(roots) {
        Ok(hardware) => write_new(study_dir, &file, &serde_json::to_vec_pretty(&hardware)?),
        Err(unrecorded) => {
            // Said in the record itself: a later report must not take the host it finds for the one that ran.
            write_new(
                study_dir,
                &file,
                &serde_json::to_vec(&Unrecorded { unrecorded })?,
            )?;
            anyhow::bail!(unrecorded)
        }
    }
}

/// What is left in place of an end record that could not be taken. It does not read as one.
#[derive(Serialize)]
struct Unrecorded {
    unrecorded: &'static str,
}

/// The recorded baseline against the hardware the campaign ended on, or against the hardware now
/// while it has not ended; or why not (`HostHardwareNotRecorded`).
pub fn status(
    roots: &Roots,
    study_dir: &File,
    uid: u32,
    campaign: &str,
) -> Result<(), &'static str> {
    let file = super::report_store::baseline_name("host-hardware", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    let before: Hardware = read_private(study_dir, &file, uid)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or("HostHardwareNotRecorded")?;
    let end = super::report_store::baseline_name("host-hardware-final", campaign)
        .map_err(|_| "CampaignIdentityInvalid")?;
    match read_private(study_dir, &end, uid) {
        Ok(bytes) => compare(
            &before,
            &serde_json::from_slice::<Hardware>(&bytes).map_err(|_| "HostHardwareNotRecorded")?,
        ),
        // Only a record that is not there stands for "not ended"; a damaged one proves nothing.
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            compare(&before, &capture(roots)?)
        }
        Err(_) => Err("HostHardwareNotRecorded"),
    }
}

/// How the host now differs from the one a finished campaign ended on. Said beside the campaign's own status, never
/// in place of it; `None` while it has not ended, or when nothing differs.
pub fn drift_since_end(
    roots: &Roots,
    study_dir: &File,
    uid: u32,
    campaign: &str,
) -> Option<&'static str> {
    let file = super::report_store::baseline_name("host-hardware-final", campaign).ok()?;
    let end: Hardware = serde_json::from_slice(&read_private(study_dir, &file, uid).ok()?).ok()?;
    capture(roots).and_then(|now| compare(&end, &now)).err()
}

#[cfg(test)]
#[path = "host_hardware_tests.rs"]
pub(in crate::autotune::research) mod tests;

/// Whether any PCI device of base class 0x03 (display controller) is present.
/// Whether some PCI display controller is not one of `cards`, counted by vendor and device id so that two alike
/// need two cards.
fn has_display_controller_without_a_card(sys: &Path, cards: &[(String, Gpu)]) -> bool {
    let Ok(entries) = std::fs::read_dir(sys.join("bus/pci/devices")) else {
        return false;
    };
    let mut unclaimed: Vec<(&str, &str)> = cards
        .iter()
        .map(|(_, gpu)| (gpu.vendor.as_str(), gpu.device.as_str()))
        .collect();
    entries.flatten().any(|entry| {
        let path = entry.path();
        if !text(&path.join("class")).is_some_and(|class| class.starts_with("0x03")) {
            return false;
        }
        let identity = (text(&path.join("vendor")), text(&path.join("device")));
        let claimed = unclaimed.iter().position(|(vendor, device)| {
            identity.0.as_deref() == Some(*vendor) && identity.1.as_deref() == Some(*device)
        });
        claimed.map(|index| unclaimed.swap_remove(index)).is_none()
    })
}
