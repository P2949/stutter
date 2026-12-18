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

use super::{
    gpu_bounded_read::{BoundedRead, read_regular_bounded},
    gpu_summary::SummaryFile,
};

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
    /// Material thermal-control settings: the fan curve and its limits, zero-RPM mode, acoustic limits and
    /// the critical temperatures. Empty only in a receipt that predates the binding, which never qualifies.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub thermal: BTreeMap<String, String>,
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
    hwmon_text(device, name)?
        .parse()
        .map_err(|_| IdentityError::Malformed(name))
}

fn hwmon_text(device: &Path, name: &'static str) -> Result<String, IdentityError> {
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
    found.ok_or(IdentityError::Missing(name))
}

/// The setting part of an overdrive file: everything before its `OD_RANGE:` block (the range is a hardware
/// constant, the setting is what a profile changes).
fn od_setting(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .take_while(|line| *line != "OD_RANGE:")
        .collect::<Vec<_>>()
        .join("|")
}

const FAN_CONTROLS: [&str; 6] = [
    "acoustic_limit_rpm_threshold",
    "acoustic_target_rpm_threshold",
    "fan_curve",
    "fan_minimum_pwm",
    "fan_target_temperature",
    "fan_zero_rpm_enable",
];
const HWMON_THERMAL: [&str; 6] = [
    "temp1_crit",
    "temp1_emergency",
    "temp2_crit",
    "temp2_emergency",
    "temp3_crit",
    "temp3_emergency",
];

/// Every material thermal-control setting. An unreadable one is an error, never a default: a qualification
/// that cannot name its fan curve and temperature limits does not describe a configuration.
fn capture_thermal(device: &Path) -> Result<BTreeMap<String, String>, IdentityError> {
    let mut thermal = BTreeMap::new();
    for name in FAN_CONTROLS {
        let text =
            read(&device.join("gpu_od/fan_ctrl").join(name)).ok_or(IdentityError::Missing(name))?;
        thermal.insert(name.to_owned(), od_setting(&text));
    }
    for name in HWMON_THERMAL {
        thermal.insert(name.to_owned(), hwmon_text(device, name)?);
    }
    Ok(thermal)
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
        thermal: capture_thermal(device)?,
    })
}

impl ConfigIdentity {
    /// SHA-256 of the canonical encoding (fixed field order, sorted software map).
    pub fn fingerprint(&self) -> String {
        stutter_core::hash::sha256_hex(&serde_json::to_vec(self).unwrap_or_default())
    }
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// The workload a qualification covered, or the workload being admitted. Coverage is never read from the
/// receipt's claim: the verifier derives the longest covered attempt from the raw run windows, and a claim
/// that exceeds it is forged.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub game_app_id: u32,
    pub game_build: String,
    pub proton_sources: Vec<String>,
    /// The longest single attempt, in seconds. On a receipt: what the producer claims. On a request: the
    /// attempt length being admitted (zero is never admitted).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub max_attempt_seconds: u32,
    /// Whether a long-session (soak) workload is requested. No receipt covers one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub long_session: bool,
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
    /// The typed per-run facts of a version-2 run; absent from a legacy run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facts: Option<super::gpu_qualification_facts::RunFacts>,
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

    pub fn seal_record(&mut self) {
        self.record_sha256 = stutter_core::hash::sha256_hex(&self.hash_input());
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
    /// Authentic and sealed, but it claims more than its own raw evidence shows.
    Overclaimed,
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
            Self::Overclaimed => "GpuQualificationOverclaimed",
            Self::Stale => "GpuQualificationStale",
            Self::CurrentConfigUnreadable(_) => "GpuConfigUnreadable",
            Self::ConfigDrift => "GpuConfigDrift",
            Self::OutsideEnvelope => "GpuQualificationOutsideEnvelope",
            Self::InsufficientEvidence(_) => "GpuQualificationInsufficient",
        }
    }
}

/// What the raw evidence itself establishes, independent of every receipt claim.
#[derive(Debug, PartialEq)]
pub struct Reconstruction {
    pub launches: usize,
    /// Seconds of benchmarked GPU-heavy rendering, summed from the evidence's own measured durations.
    pub sustained_seconds: u64,
    /// The longest single attempt window among the runs, in seconds.
    pub longest_attempt_seconds: u64,
    /// The longest uninterrupted measured exposure of one continuous-stratum run; zero when none was evidenced.
    pub continuous_seconds: u64,
}

fn read_evidence(dir: &Path, run: &RunRecord) -> Result<Vec<u8>, &'static str> {
    let name = Path::new(&run.evidence_file);
    if name.components().count() != 1 || run.evidence_file.contains('/') {
        return Err("raw evidence name is not a plain file name");
    }
    let path = dir.join(name);
    let bytes = match read_regular_bounded(&path, MAX_EVIDENCE_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err("raw evidence missing"),
        Err(BoundedRead::NotRegular) => return Err("raw evidence is not a bounded regular file"),
        Err(BoundedRead::Unreadable) => return Err("raw evidence unreadable"),
    };
    if stutter_core::hash::sha256_hex(&bytes) != run.evidence_sha256 {
        return Err("raw evidence changed");
    }
    Ok(bytes)
}

/// Re-derive the facts the qualification rests on from the typed raw evidence and the run windows. The
/// hashes only prove the files are the ones the receipt names; every number used here comes from the files.
pub fn reconstruct(receipt: &Receipt, evidence_dir: &Path) -> Result<Reconstruction, &'static str> {
    let mut windows: Vec<(u64, u64)> = Vec::new();
    let mut sustained = 0_u64;
    let mut longest = 0_u64;
    let mut continuous = 0_u64;
    let mut gpu: Option<String> = None;
    let mut game: Option<String> = None;
    // One raw file is one capture: the same file (or the same run id) cannot stand behind several runs with their own
    // windows. Equal measured values in distinct files are real data and are not refused.
    let mut seen: std::collections::BTreeSet<(&str, &str)> = std::collections::BTreeSet::new();
    // The distinct game processes behind the captures: several captures of one process are one launch.
    let mut processes: std::collections::BTreeSet<(String, u32, u64)> =
        std::collections::BTreeSet::new();
    for run in &receipt.runs {
        if !seen.insert(("file", run.evidence_file.as_str()))
            || !seen.insert(("id", run.id.as_str()))
            || run
                .facts
                .as_ref()
                .is_some_and(|facts| !seen.insert(("capture", facts.capture_file.as_str())))
        {
            return Err("a raw capture or run identity is claimed by more than one run");
        }
        if run.ended_unix <= run.started_unix
            || !super::gpu_attempt_marker::is_boot_id(&run.boot_id)
        {
            return Err("a launch window or boot is invalid");
        }
        let window = run.ended_unix - run.started_unix;
        // A legacy run's facts would be read by nobody, so it may not carry any.
        let loaded = if receipt.procedure == super::gpu_qualification_facts::WITNESSED_PROCEDURE {
            let capture = super::gpu_qualification_facts::capture_of(receipt, run, evidence_dir)?;
            processes.insert((
                capture.boot_id.clone(),
                capture.pid.as_u32(),
                capture.start_ticks,
            ));
            Some(capture.loaded_seconds())
        } else if run.facts.is_some() {
            return Err("a legacy receipt carries witness facts");
        } else {
            None
        };
        longest = longest.max(window);
        windows.push((run.started_unix, run.ended_unix));
        // Ordinary play has no benchmark summary: its capture is the whole evidence.
        if let Some(loaded) = loaded
            && run.stratum == CONTINUOUS_STRATUM
        {
            read_evidence(evidence_dir, run)?;
            sustained = sustained.saturating_add(loaded);
            continuous = continuous.max(loaded);
            continue;
        }
        let summary: SummaryFile = serde_json::from_slice(&read_evidence(evidence_dir, run)?)
            .map_err(|_| "raw evidence is not a typed benchmark summary")?;
        let data = summary.data;
        if summary.root_type != "worldBenchmarkSummary" {
            return Err("raw evidence is not a world benchmark summary");
        }
        let finite = [data.average_fps, data.min_fps, data.max_fps, data.time]
            .iter()
            .all(|value| value.is_finite() && *value > 0.0);
        if !finite
            || data.frames == 0
            || data.width == 0
            || data.height == 0
            || data.min_fps > data.average_fps + 1e-6
            || data.max_fps + 1e-6 < data.average_fps
        {
            return Err("a benchmark summary is internally inconsistent");
        }
        // Frames over measured time must agree with the reported average, or the numbers do not belong together.
        let derived = data.frames as f64 / data.time;
        if (derived - data.average_fps).abs() > data.average_fps * 0.05 {
            return Err("a benchmark summary's frame count, time and average disagree");
        }
        if !data.gpu_name.contains("AMD")
            || gpu.get_or_insert_with(|| data.gpu_name.clone()) != &data.gpu_name
        {
            return Err("benchmark summaries name different or non-AMD GPUs");
        }
        if game.get_or_insert_with(|| data.game_version.clone()) != &data.game_version {
            return Err("benchmark summaries name different game versions");
        }
        let window = run.ended_unix - run.started_unix;
        if data.time > window as f64 + 1.0 {
            return Err("a benchmark ran longer than the launch window that contains it");
        }
        // Elapsed benchmark time is not exposure: a witnessed run counts only the time its own capture shows the game loading
        // the GPU, so a summary cannot supply seconds the sampler never saw busy.
        let elapsed = data.time.floor() as u64;
        sustained = sustained.saturating_add(loaded.map_or(elapsed, |loaded| loaded.min(elapsed)));
    }
    windows.sort_unstable();
    if windows.windows(2).any(|pair| pair[1].0 < pair[0].1) {
        return Err("launch windows overlap");
    }
    Ok(Reconstruction {
        // A legacy receipt has no process identity, so its runs are all it can count.
        launches: if receipt.procedure == super::gpu_qualification_facts::WITNESSED_PROCEDURE {
            processes.len()
        } else {
            receipt.runs.len()
        },
        sustained_seconds: sustained,
        longest_attempt_seconds: longest,
        continuous_seconds: continuous,
    })
}

/// Journal replay: the number of GPU fault events the kernel journal holds from `from_unix` on, or `Err`
/// when the journal cannot be read. The verifier never believes the receipt's own count.
pub type Replay<'a> = &'a mut dyn FnMut(u64) -> Result<u32, ()>;

/// Recompute every criterion from the receipt, its typed raw evidence and the journal. `current` is the
/// configuration read from the device now; `envelope_now` is the workload being admitted (`None`: only the
/// configuration is being asked about, which can never authorize a launch).
pub fn verify(
    bytes: Option<&[u8]>,
    current: &Result<ConfigIdentity, IdentityError>,
    now_unix: u64,
    evidence_dir: &Path,
    envelope_now: Option<&Envelope>,
    replay: Replay<'_>,
) -> Status {
    let Some(bytes) = bytes else {
        return Status::Missing;
    };
    let Ok(receipt) = serde_json::from_slice::<Receipt>(bytes) else {
        return Status::Unreadable;
    };
    let witnessed = receipt.procedure == super::gpu_qualification_facts::WITNESSED_PROCEDURE;
    if receipt.schema != SCHEMA_VERSION || !(witnessed || receipt.procedure == PROCEDURE_VERSION) {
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
    if receipt.config.thermal.is_empty() {
        return Status::InsufficientEvidence(
            "thermal controls were not bound to the qualification",
        );
    }
    let current = match current {
        Ok(identity) => identity,
        Err(error) => return Status::CurrentConfigUnreadable(error.to_string()),
    };
    if current.fingerprint() != receipt.config_fingerprint {
        return Status::ConfigDrift;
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
        run.started_unix < receipt.journal.from_unix || run.ended_unix > receipt.journal.to_unix
    }) {
        return Status::InsufficientEvidence("a launch is outside the journal coverage");
    }
    if receipt.runs.iter().any(|run| run.stratum.is_empty()) {
        return Status::InsufficientEvidence("a launch has no workload stratum");
    }
    if receipt.runs.iter().any(|run| !run.clean) {
        return Status::InsufficientEvidence("a launch is recorded unclean");
    }
    let facts = match reconstruct(&receipt, evidence_dir) {
        Ok(facts) => facts,
        Err(why) => return Status::InsufficientEvidence(why),
    };
    // The runs are counted, but a launch is a game process: several captures of one process are one launch.
    if facts.launches < MIN_CLEAN_RUNS {
        return Status::InsufficientEvidence("too few distinct launches");
    }
    if facts.sustained_seconds < MIN_SUSTAINED_SECONDS {
        return Status::InsufficientEvidence("measured sustained exposure too short");
    }
    if receipt.sustained_seconds > facts.sustained_seconds
        || u64::from(receipt.envelope.max_attempt_seconds) > facts.longest_attempt_seconds
    {
        // The producer claimed more than its own evidence shows.
        return Status::Overclaimed;
    }
    if !receipt.restore_proven {
        return Status::InsufficientEvidence("restoration not proven");
    }
    // The journal is asked again, over the whole qualification window and everything since it.
    match replay(receipt.journal.from_unix) {
        Ok(0) => {}
        Ok(_) => return Status::InsufficientEvidence("the journal holds a GPU fault event"),
        Err(()) => return Status::InsufficientEvidence("the journal could not be replayed"),
    }
    if let Some(wanted) = envelope_now
        && (wanted.game_app_id != receipt.envelope.game_app_id
            || wanted.game_build != receipt.envelope.game_build
            || wanted.proton_sources.is_empty()
            || !deadline_covered(wanted, &facts))
    {
        return Status::OutsideEnvelope;
    }
    Status::Qualified
}

/// The longest hard deadline an ordinary (short) attempt may be given. It is a safety bound, never a claim of
/// how long the GPU was exposed: the exposure is the native benchmark's own measured render, bounded by the
/// preliminary evidence and by the per-attempt health checks.
pub const SHORT_DEADLINE_MAX_SECONDS: u32 = 720;
/// The stratum of a run that is one uninterrupted exposure rather than a repeated short benchmark.
pub const CONTINUOUS_STRATUM: &str = "continuous";

/// Whether the requested hard deadline and mode are authorized by the evidence. A short attempt needs only a
/// bounded, stated deadline. A long session is a separate, progressive authorization: it may run for at most twice
/// the longest uninterrupted exposure the raw evidence itself proves, so a session never outruns what was observed.
fn deadline_covered(wanted: &Envelope, facts: &Reconstruction) -> bool {
    let deadline = u64::from(wanted.max_attempt_seconds);
    if deadline == 0 {
        false
    } else if wanted.long_session {
        facts.continuous_seconds > 0 && deadline <= facts.continuous_seconds.saturating_mul(2)
    } else {
        wanted.max_attempt_seconds <= SHORT_DEADLINE_MAX_SECONDS
    }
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

/// The software identity read now (never cached: a driver swapped under a running process is a change).
pub fn software_identity() -> BTreeMap<String, String> {
    let mut software = BTreeMap::new();
    if let Ok(path) = std::fs::canonicalize("/run/opengl-driver") {
        software.insert("graphics_driver".to_owned(), path.display().to_string());
    }
    software
}

/// The production gate: receipt and evidence live beside the incident records in `state_dir`.
pub fn production_gate(state_dir: &Path) -> Gate {
    Gate {
        receipt_path: state_dir.join(RECEIPT_FILE),
        evidence_dir: state_dir.join("gpu-qualification-evidence"),
        // An unreadable or ambiguous device resolves to a path that cannot be read, so it never qualifies.
        device: sole_amd_device(Path::new("/sys/class/drm"))
            .unwrap_or_else(|| PathBuf::from("/nonexistent/gpu-device")),
        software: None,
    }
}

/// Where a running guard finds what it needs to ask the question.
pub struct Gate {
    pub receipt_path: PathBuf,
    pub evidence_dir: PathBuf,
    pub device: PathBuf,
    /// A fixed software identity (tests); `None` reads it from the running system every time.
    pub software: Option<BTreeMap<String, String>>,
}

impl Gate {
    /// The configuration read from the device now.
    pub fn current_identity(&self) -> Result<ConfigIdentity, IdentityError> {
        let release = read(Path::new("/proc/sys/kernel/osrelease")).unwrap_or_default();
        let software = self.software.clone().unwrap_or_else(software_identity);
        // The production identity names the graphics driver; an unreadable driver path must not vanish from it.
        if self.software.is_none() && !software.contains_key("graphics_driver") {
            return Err(IdentityError::Missing("graphics driver path"));
        }
        capture_identity(&self.device, &release, software)
    }

    /// The current status. Any read failure is a refusal. `replay` re-reads the kernel journal.
    pub fn status(&self, now_unix: u64, envelope: Option<&Envelope>, replay: Replay<'_>) -> Status {
        let Ok(bytes) = read_regular_bounded(&self.receipt_path, MAX_RECEIPT_BYTES) else {
            return Status::Unreadable;
        };
        verify(
            bytes.as_deref(),
            &self.current_identity(),
            now_unix,
            &self.evidence_dir,
            envelope,
            replay,
        )
    }
}

#[cfg(test)]
#[path = "gpu_qualification_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "gpu_qualification_host_tests.rs"]
mod host_tests;

#[cfg(test)]
#[path = "gpu_qualification_read_tests.rs"]
mod read_tests;
