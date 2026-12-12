//! A read-only GPU configuration identity and an evidence-bound qualification receipt (GPU remediation
//! GPU-03, incident review G5/G6).
//!
//! The incident acknowledgement is an owner-only, content-bound review of one historical incident. It says
//! nothing about the GPU configuration the next campaign would run on. This module adds the missing,
//! separate condition: a receipt that a *named, measured configuration* completed a frozen qualification
//! programme without a GPU fault. It never writes a GPU setting, never creates or reads an
//! acknowledgement, and refuses anything it cannot recompute from raw evidence.
//!
//! Trust limit: the receipt is written by the same user that reads it. Its hash is an integrity check
//! against accident and partial writes, not a defence against that user.

use std::{
    collections::BTreeMap,
    io::Read,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const PROCEDURE_VERSION: u32 = 1;
pub const RECEIPT_FILE: &str = "gpu-qualification.json";
/// Valid native launches needed to qualify a configuration (owner revision: preliminary eligibility,
/// not exhaustive reliability certification; the guarded research campaign adds more exposure).
pub const MIN_CLEAN_RUNS: usize = 5;
/// Continuous or repeated-native-benchmark GPU-heavy exposure needed, in seconds.
pub const MIN_SUSTAINED_SECONDS: u64 = 300;
/// A receipt older than this is stale.
pub const FRESHNESS_SECONDS: u64 = 30 * 24 * 3600;
const MAX_RECEIPT_BYTES: u64 = 512 * 1024;
const MAX_EVIDENCE_BYTES: u64 = 64 * 1024 * 1024;

/// Stable settings only. Dynamic clocks, temperatures and load are run observations, never keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigIdentity {
    pub pci_slot: String,
    pub vendor_id: String,
    pub device_id: String,
    pub subsystem_vendor_id: String,
    pub subsystem_device_id: String,
    pub vbios_version: String,
    pub kernel_release: String,
    pub dpm_force_level: String,
    pub active_power_profile: String,
    pub power_cap_uw: u64,
    pub power_cap_default_uw: u64,
    pub voltage_offset_mv: i64,
    pub sclk_offset_mhz: i64,
    /// Caller-supplied software identity (for example the graphics driver store path).
    pub software: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IdentityError {
    Missing(&'static str),
    Malformed(&'static str),
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(field) => write!(f, "GPU setting `{field}` could not be read"),
            Self::Malformed(field) => write!(f, "GPU setting `{field}` is not understood"),
        }
    }
}

fn read(path: &Path) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(8192)
        .read_to_string(&mut text)
        .ok()?;
    // Some sysfs files (pp_od_clk_voltage) are NUL-padded; the padding is not content.
    let text = text.replace('\0', "").trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn field(device: &Path, name: &'static str) -> Result<String, IdentityError> {
    read(&device.join(name)).ok_or(IdentityError::Missing(name))
}

/// The number on the line after `key:` in `pp_od_clk_voltage` (`-120mV`, `0Mhz`).
fn od_value(text: &str, key: &str) -> Option<i64> {
    let mut lines = text.lines().map(str::trim);
    lines.find(|line| *line == format!("{key}:"))?;
    let value = lines.next()?;
    let digits: String = value
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    digits.parse().ok()
}

fn active_profile(text: &str) -> Option<String> {
    text.lines().find(|line| line.contains('*')).map(|line| {
        line.replace('*', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    })
}

fn hwmon_u64(device: &Path, name: &'static str) -> Result<u64, IdentityError> {
    let hwmon = device.join("hwmon");
    let mut found = None;
    for entry in std::fs::read_dir(&hwmon)
        .map_err(|_| IdentityError::Missing("hwmon"))?
        .flatten()
    {
        if let Some(text) = read(&entry.path().join(name)) {
            if found.is_some() {
                return Err(IdentityError::Malformed("hwmon is ambiguous"));
            }
            found = Some(text);
        }
    }
    found
        .ok_or(IdentityError::Missing(name))?
        .parse()
        .map_err(|_| IdentityError::Malformed(name))
}

/// Capture the stable identity of the GPU whose sysfs `device` directory is given. Every required
/// field must be readable; nothing is defaulted.
pub fn capture_identity(
    device: &Path,
    kernel_release: &str,
    software: BTreeMap<String, String>,
) -> Result<ConfigIdentity, IdentityError> {
    let pci_slot = std::fs::canonicalize(device)
        .ok()
        .and_then(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .ok_or(IdentityError::Missing("pci_slot"))?;
    let od = field(device, "pp_od_clk_voltage")?;
    Ok(ConfigIdentity {
        pci_slot,
        vendor_id: field(device, "vendor")?,
        device_id: field(device, "device")?,
        subsystem_vendor_id: field(device, "subsystem_vendor")?,
        subsystem_device_id: field(device, "subsystem_device")?,
        vbios_version: field(device, "vbios_version")?,
        kernel_release: (!kernel_release.is_empty())
            .then(|| kernel_release.to_owned())
            .ok_or(IdentityError::Missing("kernel_release"))?,
        dpm_force_level: field(device, "power_dpm_force_performance_level")?,
        active_power_profile: active_profile(&field(device, "pp_power_profile_mode")?)
            .ok_or(IdentityError::Malformed("pp_power_profile_mode"))?,
        power_cap_uw: hwmon_u64(device, "power1_cap")?,
        power_cap_default_uw: hwmon_u64(device, "power1_cap_default")?,
        voltage_offset_mv: od_value(&od, "OD_VDDGFX_OFFSET")
            .ok_or(IdentityError::Malformed("OD_VDDGFX_OFFSET"))?,
        sclk_offset_mhz: od_value(&od, "OD_SCLK_OFFSET")
            .ok_or(IdentityError::Malformed("OD_SCLK_OFFSET"))?,
        software,
    })
}

impl ConfigIdentity {
    /// SHA-256 of the canonical encoding (fixed field order, sorted software map).
    pub fn fingerprint(&self) -> String {
        stutter_core::hash::sha256_hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

/// The workloads the qualification covered. A change outside it is not covered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub game_app_id: u32,
    pub game_build: String,
    pub proton_sources: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub id: String,
    pub stratum: String,
    pub boot_id: String,
    pub started_unix: u64,
    pub ended_unix: u64,
    pub clean: bool,
    /// The raw evidence file (relative name) and its SHA-256.
    pub evidence_file: String,
    pub evidence_sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalCoverage {
    pub from_unix: u64,
    pub to_unix: u64,
    pub readable: bool,
    pub fatal_events: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub schema: u32,
    pub procedure: u32,
    pub created_unix: u64,
    pub config: ConfigIdentity,
    pub config_fingerprint: String,
    pub envelope: Envelope,
    pub runs: Vec<RunRecord>,
    pub sustained_seconds: u64,
    pub journal: JournalCoverage,
    pub restore_proven: bool,
    /// What the producer claims; the verifier recomputes it and never trusts it.
    pub claimed_outcome: String,
    pub record_sha256: String,
}

impl Receipt {
    fn hash_input(&self) -> Vec<u8> {
        let mut copy = self.clone();
        copy.record_sha256 = String::new();
        serde_json::to_vec(&copy).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn seal(mut self) -> Self {
        self.config_fingerprint = self.config.fingerprint();
        self.record_sha256 = stutter_core::hash::sha256_hex(&self.hash_input());
        self
    }
}

/// Why the configuration is or is not qualified; each non-qualified state names the missing condition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Qualified,
    Missing,
    Unreadable,
    SchemaMismatch,
    Forged,
    ClaimedFailure,
    Stale,
    CurrentConfigUnreadable(String),
    ConfigDrift,
    OutsideEnvelope,
    InsufficientEvidence(&'static str),
}

impl Status {
    pub fn is_qualified(&self) -> bool {
        matches!(self, Self::Qualified)
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Qualified => "Qualified",
            Self::Missing => "GpuQualificationMissing",
            Self::Unreadable => "GpuQualificationUnreadable",
            Self::SchemaMismatch => "GpuQualificationSchemaMismatch",
            Self::Forged => "GpuQualificationForged",
            Self::ClaimedFailure => "GpuQualificationFailed",
            Self::Stale => "GpuQualificationStale",
            Self::CurrentConfigUnreadable(_) => "GpuConfigUnreadable",
            Self::ConfigDrift => "GpuConfigDrift",
            Self::OutsideEnvelope => "GpuQualificationOutsideEnvelope",
            Self::InsufficientEvidence(_) => "GpuQualificationInsufficient",
        }
    }
}

fn evidence_matches(dir: &Path, run: &RunRecord) -> bool {
    let name = Path::new(&run.evidence_file);
    if name.components().count() != 1 || run.evidence_file.contains('/') {
        return false;
    }
    let path = dir.join(name);
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return false;
    };
    if !meta.is_file() || meta.len() > MAX_EVIDENCE_BYTES {
        return false;
    }
    std::fs::read(&path)
        .map(|bytes| stutter_core::hash::sha256_hex(&bytes) == run.evidence_sha256)
        .unwrap_or(false)
}

/// Recompute every criterion from the receipt and its raw evidence. `current` is the configuration read
/// from the device now; `envelope_now` is the workload being admitted (None: only the configuration is
/// being asked about).
pub fn verify(
    bytes: Option<&[u8]>,
    current: &Result<ConfigIdentity, IdentityError>,
    now_unix: u64,
    evidence_dir: &Path,
    envelope_now: Option<&Envelope>,
) -> Status {
    let Some(bytes) = bytes else {
        return Status::Missing;
    };
    let Ok(receipt) = serde_json::from_slice::<Receipt>(bytes) else {
        return Status::Unreadable;
    };
    if receipt.schema != SCHEMA_VERSION || receipt.procedure != PROCEDURE_VERSION {
        return Status::SchemaMismatch;
    }
    if stutter_core::hash::sha256_hex(&receipt.hash_input()) != receipt.record_sha256
        || receipt.config.fingerprint() != receipt.config_fingerprint
    {
        return Status::Forged;
    }
    if receipt.claimed_outcome != "passed" {
        return Status::ClaimedFailure;
    }
    if now_unix < receipt.created_unix || now_unix - receipt.created_unix > FRESHNESS_SECONDS {
        return Status::Stale;
    }
    let current = match current {
        Ok(identity) => identity,
        Err(error) => return Status::CurrentConfigUnreadable(error.to_string()),
    };
    if current.fingerprint() != receipt.config_fingerprint {
        return Status::ConfigDrift;
    }
    if let Some(wanted) = envelope_now
        && (wanted.game_app_id != receipt.envelope.game_app_id
            || wanted.game_build != receipt.envelope.game_build
            || !wanted
                .proton_sources
                .iter()
                .all(|source| receipt.envelope.proton_sources.contains(source)))
    {
        return Status::OutsideEnvelope;
    }
    // Criteria are recomputed here, never read from the claim.
    let mut ids = std::collections::BTreeSet::new();
    if !receipt.runs.iter().all(|run| ids.insert(run.id.as_str())) {
        return Status::Forged;
    }
    if receipt.runs.len() < MIN_CLEAN_RUNS {
        return Status::InsufficientEvidence("too few launches");
    }
    if receipt.runs.iter().any(|run| {
        !run.clean
            || run.ended_unix <= run.started_unix
            || run.started_unix < receipt.journal.from_unix
            || run.ended_unix > receipt.journal.to_unix
    }) {
        return Status::InsufficientEvidence("a launch is unclean or outside the journal coverage");
    }
    let strata: std::collections::BTreeSet<&str> = receipt
        .runs
        .iter()
        .map(|run| run.stratum.as_str())
        .collect();
    if strata.is_empty() || strata.contains("") {
        return Status::InsufficientEvidence("a launch has no workload stratum");
    }
    if receipt.sustained_seconds < MIN_SUSTAINED_SECONDS {
        return Status::InsufficientEvidence("sustained exposure too short");
    }
    if !receipt.journal.readable || receipt.journal.fatal_events != 0 {
        return Status::InsufficientEvidence("journal unreadable or a fatal event recorded");
    }
    if !receipt.restore_proven {
        return Status::InsufficientEvidence("restoration not proven");
    }
    if !receipt
        .runs
        .iter()
        .all(|run| evidence_matches(evidence_dir, run))
    {
        return Status::InsufficientEvidence("raw evidence missing or changed");
    }
    Status::Qualified
}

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

/// The production gate: receipt and evidence live beside the incident records in `state_dir`.
pub fn production_gate(state_dir: &Path) -> Gate {
    let mut software = BTreeMap::new();
    if let Ok(path) = std::fs::canonicalize("/run/opengl-driver") {
        software.insert("graphics_driver".to_owned(), path.display().to_string());
    }
    Gate {
        receipt_path: state_dir.join(RECEIPT_FILE),
        evidence_dir: state_dir.join("gpu-qualification-evidence"),
        // An unreadable or ambiguous device resolves to a path that cannot be read, so it never qualifies.
        device: sole_amd_device(Path::new("/sys/class/drm"))
            .unwrap_or_else(|| PathBuf::from("/nonexistent/gpu-device")),
        software,
    }
}

/// Where a running guard finds what it needs to ask the question.
pub struct Gate {
    pub receipt_path: PathBuf,
    pub evidence_dir: PathBuf,
    pub device: PathBuf,
    pub software: BTreeMap<String, String>,
}

impl Gate {
    /// The configuration read from the device now.
    pub fn current_identity(&self) -> Result<ConfigIdentity, IdentityError> {
        let release = read(Path::new("/proc/sys/kernel/osrelease")).unwrap_or_default();
        capture_identity(&self.device, &release, self.software.clone())
    }

    /// The current status. Any read failure is a refusal.
    pub fn status(&self, now_unix: u64, envelope: Option<&Envelope>) -> Status {
        let bytes = match std::fs::metadata(&self.receipt_path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(_) => return Status::Unreadable,
            Ok(meta) if !meta.is_file() || meta.len() > MAX_RECEIPT_BYTES => {
                return Status::Unreadable;
            }
            Ok(_) => match std::fs::read(&self.receipt_path) {
                Ok(bytes) => Some(bytes),
                Err(_) => return Status::Unreadable,
            },
        };
        let release = read(Path::new("/proc/sys/kernel/osrelease")).unwrap_or_default();
        let current = capture_identity(&self.device, &release, self.software.clone());
        verify(
            bytes.as_deref(),
            &current,
            now_unix,
            &self.evidence_dir,
            envelope,
        )
    }
}

#[cfg(test)]
#[path = "gpu_qualification_tests.rs"]
mod tests;
