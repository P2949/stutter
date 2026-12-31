//! A read-only receipt of what is actually deployed (PLAN G8): which binary each Stutter unit runs,
//! whether that binary is the pinned one, and whether the units are active. A pin in a flake and a
//! built store object are not a running service; this reads the running service. It launches nothing,
//! changes nothing and is run by the administrator against the real `systemctl`. The verifier accepts
//! G8 only when a receipt names the very binary that is verifying the campaign and that binary is the
//! expected pin.

use std::{
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use serde::{Deserialize, Serialize};

use super::deploy_qualification::{self as qualification, DeployReview, Deployment, SmokeEvidence};

/// A binary larger than this is not a Stutter release.
const MAX_BINARY_BYTES: u64 = 512 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitReceipt {
    pub unit: String,
    pub active_state: String,
    /// The store path the unit executes (from `ExecStart`).
    pub exec_path: String,
    /// SHA-256 of that configured binary.
    pub binary_sha256: String,
    /// Drop-ins of the unit that are not files of the store: settings no system closure holds.
    #[serde(default)]
    pub undeclared_drop_ins: Vec<String>,
    /// The unit's main process (`MainPID`); zero when it has none.
    #[serde(default)]
    pub main_pid: u32,
    /// SHA-256 of the executable that process is actually running (`/proc/<pid>/exe`): a configured
    /// path is not necessarily the binary currently executing.
    #[serde(default)]
    pub running_binary_sha256: Option<String>,
    /// The first argument of that process (`/proc/<pid>/cmdline`), readable without privilege: for a
    /// content-addressed store binary it names the very file the process was started from. It is
    /// what the process itself reports, so it is weaker than the executable hash above, which only a
    /// privileged reader can take.
    #[serde(default)]
    pub running_argv0: Option<String>,
    /// The process's start time in clock ticks (`/proc/<pid>/stat`), binding the receipt to one
    /// process so a recycled pid is not mistaken for it.
    #[serde(default)]
    pub start_ticks: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployReceipt {
    pub schema: u32,
    pub captured_unix: u64,
    /// The boot the receipt was taken in: a receipt from before a reboot says nothing about now.
    #[serde(default)]
    pub boot_id: Option<String>,
    pub units: Vec<UnitReceipt>,
    /// The pin the administrator expects (SHA-256 of the release binary).
    pub expected_binary_sha256: String,
    /// Every unit runs a binary whose hash is the expected pin.
    pub binary_matches_pin: bool,
    /// Every unit is `active`.
    pub units_active: bool,
    /// What the smoke of the installed service said, when one was named at capture.
    #[serde(default)]
    pub smoke: Option<SmokeEvidence>,
    /// The running system closure, when its own unit files name every unit's executable.
    #[serde(default)]
    pub toplevel: Option<String>,
    /// The NixosConf commit that system says it was built from.
    #[serde(default)]
    pub configuration_revision: Option<String>,
    /// The closure of the generation before it, retained to go back to.
    #[serde(default)]
    pub rollback_toplevel: Option<String>,
    /// Every closure a system generation held at capture: the owner's approved rollback must be one.
    #[serde(default)]
    pub retained_toplevels: Vec<String>,
}

/// The value of one `Key=value` line of `systemctl show`.
fn property<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}

/// The executable of the unit from its `ExecStart={ path=... ; argv[]=... }` property.
pub fn exec_path(show: &str) -> Option<String> {
    let value = property(show, "ExecStart")?;
    let path = value.split("path=").nth(1)?.split(" ;").next()?.trim();
    (!path.is_empty()).then(|| path.to_owned())
}

/// SHA-256 of the regular file at `path`, which must be an immutable store object.
pub fn binary_sha256(path: &Path, store_root: &Path) -> anyhow::Result<String> {
    anyhow::ensure!(
        path.starts_with(store_root),
        "the unit does not run an immutable store binary"
    );
    let canonical = std::fs::canonicalize(path)?;
    anyhow::ensure!(
        canonical.starts_with(std::fs::canonicalize(store_root)?),
        "the binary resolves outside the store"
    );
    let meta = std::fs::metadata(&canonical)?;
    anyhow::ensure!(
        meta.is_file() && meta.len() <= MAX_BINARY_BYTES,
        "the binary is not a bounded regular file"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(&canonical)?
        .take(MAX_BINARY_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(stutter_core::hash::sha256_hex(&bytes))
}

/// The hash of the executable a process is actually running (`<proc_root>/<pid>/exe`), `None` when
/// it cannot be read or is not a bounded regular file.
pub fn running_binary_sha256(pid: u32, proc_root: &Path) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let file = std::fs::File::open(proc_root.join(pid.to_string()).join("exe")).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BINARY_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BINARY_BYTES).read_to_end(&mut bytes).ok()?;
    Some(stutter_core::hash::sha256_hex(&bytes))
}

/// The first argument of a process (`<proc_root>/<pid>/cmdline`), `None` when unreadable or empty.
pub fn running_argv0(pid: u32, proc_root: &Path) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(proc_root.join(pid.to_string()).join("cmdline"))
        .ok()?
        .take(8192)
        .read_to_end(&mut bytes)
        .ok()?;
    let first = bytes.split(|byte| *byte == 0).next()?;
    (!first.is_empty()).then(|| String::from_utf8_lossy(first).into_owned())
}

/// The process's start time in clock ticks: field 22 of `<proc_root>/<pid>/stat`, counted after the
/// parenthesised command name (which may itself contain spaces or parentheses).
pub fn process_start_ticks(pid: u32, proc_root: &Path) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let mut text = String::new();
    std::fs::File::open(proc_root.join(pid.to_string()).join("stat"))
        .ok()?
        .take(8192)
        .read_to_string(&mut text)
        .ok()?;
    // After the final ')' the fields start at 3 (state); starttime is the 22nd, so the 20th here.
    text.rsplit_once(')')?
        .1
        .split_whitespace()
        .nth(19)?
        .parse()
        .ok()
}

/// What one unit is, from its `systemctl show` text, the binary it names and the process it runs.
/// `proc_root` is `/proc` (a directory of per-process entries) outside tests.
pub fn unit_receipt(
    unit: &str,
    show: &str,
    store_root: &Path,
    proc_root: &Path,
) -> anyhow::Result<UnitReceipt> {
    let exec = exec_path(show).ok_or_else(|| anyhow::anyhow!("{unit} reports no ExecStart"))?;
    let main_pid = property(show, "MainPID")
        .and_then(|value| value.trim().parse::<u32>().ok())
        .unwrap_or(0);
    Ok(UnitReceipt {
        unit: unit.to_owned(),
        active_state: property(show, "ActiveState")
            .unwrap_or("unknown")
            .to_owned(),
        binary_sha256: binary_sha256(Path::new(&exec), store_root)?,
        exec_path: exec,
        // A drop-in that cannot be followed is not one the store holds.
        undeclared_drop_ins: property(show, "DropInPaths")
            .unwrap_or_default()
            .split_whitespace()
            .filter(|drop_in| {
                !std::fs::canonicalize(drop_in).is_ok_and(|file| file.starts_with(store_root))
            })
            .map(str::to_owned)
            .collect(),
        main_pid,
        running_binary_sha256: running_binary_sha256(main_pid, proc_root),
        running_argv0: running_argv0(main_pid, proc_root),
        start_ticks: process_start_ticks(main_pid, proc_root),
    })
}

/// A unit counts as running the binary only when the configured binary hashes to it and its live, identified main
/// process is executing that hash. A process's own `argv[0]` is what it says about itself, not what runs: where the
/// image cannot be read, which for the root worker takes a privileged capture, the unit is not shown to run anything.
fn unit_runs(unit: &UnitReceipt, binary: &str) -> bool {
    unit.binary_sha256 == binary
        && unit.main_pid != 0
        && unit.start_ticks.is_some()
        && unit.running_binary_sha256.as_deref() == Some(binary)
}

/// Assemble the receipt from the units' receipts and the expected pin.
pub fn receipt(
    units: Vec<UnitReceipt>,
    expected: &str,
    now: u64,
    boot_id: Option<String>,
) -> DeployReceipt {
    let binary_matches_pin =
        !units.is_empty() && units.iter().all(|unit| unit_runs(unit, expected));
    let units_active = !units.is_empty() && units.iter().all(|unit| unit.active_state == "active");
    DeployReceipt {
        schema: 2,
        captured_unix: now,
        boot_id,
        units,
        expected_binary_sha256: expected.to_owned(),
        binary_matches_pin,
        units_active,
        smoke: None,
        toplevel: None,
        configuration_revision: None,
        rollback_toplevel: None,
        retained_toplevels: Vec::new(),
    }
}

/// The exact, root-owned `systemctl` to ask: the same trust the GPU-health journal reader requires.
pub fn trusted_systemctl(path: &Path) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::MetadataExt;
    let canonical = std::fs::canonicalize(path)?;
    let meta = std::fs::metadata(&canonical)?;
    anyhow::ensure!(
        meta.is_file() && meta.uid() == 0 && meta.mode() & 0o022 == 0,
        "systemctl is not a root-owned, non-writable regular file"
    );
    Ok(canonical)
}

/// Ask `systemctl show` about one unit (read-only).
pub fn show(systemctl: &Path, unit: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        !unit.is_empty()
            && unit.len() <= 128
            && unit
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"@.-_".contains(&b)),
        "not a unit name"
    );
    let output = Command::new(systemctl)
        .args([
            "show",
            "--no-pager",
            "-p",
            "ActiveState",
            "-p",
            "ExecStart",
            "-p",
            "MainPID",
            "-p",
            "DropInPaths",
            unit,
        ])
        .stdin(Stdio::null())
        .output()?;
    anyhow::ensure!(output.status.success(), "systemctl show failed");
    anyhow::ensure!(output.stdout.len() <= 64 * 1024, "unexpectedly long output");
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The newest deploy receipt in a study directory, if one is there and readable.
pub fn read_latest(study: &Path) -> Option<DeployReceipt> {
    // Read anchored and strict: a present receipt that is a link, oversized or malformed leaves nothing attested
    // rather than falling back to an older one.
    match super::newest_record::newest(study, "deploy-receipt-", |receipt: &DeployReceipt| {
        receipt.captured_unix
    }) {
        super::newest_record::Newest::Found(receipt) => Some(receipt),
        _ => None,
    }
}

/// The units a deployed Stutter must have, each exactly once (by name before the user instance).
pub const REQUIRED_UNIT_PREFIXES: [&str; 2] =
    ["stutter-autotune-bounded@", "stutter-privileged-worker@"];

/// A receipt older than this no longer says what is deployed now.
pub const MAX_RECEIPT_AGE_SECONDS: u64 = 24 * 60 * 60;

/// Why a receipt does not attest the deployment, or `Ok` when it does. Nothing here trusts the
/// receipt's stored summary booleans: everything is recomputed from its units, and the receipt must
/// be about this very binary, in this boot, taken recently, covering every required unit once.
/// What the receipt must be bound to besides time and boot: the campaign being verified. `revision` is the
/// Git revision embedded in the verifying binary and `campaign_source_sha256` the source identity the
/// campaign froze (a hash of the revision and binary of the build that submitted it).
pub struct CampaignBinding<'a> {
    pub revision: &'a str,
    pub campaign_source_sha256: &'a str,
}

impl<'a> CampaignBinding<'a> {
    /// The binding for a campaign that froze `campaign_source_sha256`, verified by this very build.
    pub fn for_this_build(campaign_source_sha256: &'a str) -> Self {
        Self {
            revision: env!("STUTTER_GIT_REV"),
            campaign_source_sha256,
        }
    }
}

pub fn attested(
    receipt: &DeployReceipt,
    own_binary_sha256: &str,
    current_boot: Option<&str>,
    now: u64,
    campaign: Option<CampaignBinding<'_>>,
) -> Result<(), &'static str> {
    if receipt.schema < 2 {
        return Err("ReceiptSchemaTooOld");
    }
    if receipt.expected_binary_sha256 != own_binary_sha256 {
        return Err("ReceiptPinIsNotThisBinary");
    }
    for prefix in REQUIRED_UNIT_PREFIXES {
        let matching = receipt
            .units
            .iter()
            .filter(|unit| unit.unit.starts_with(prefix))
            .count();
        match matching {
            0 => return Err("RequiredUnitMissing"),
            1 => {}
            _ => return Err("RequiredUnitDuplicated"),
        }
    }
    if receipt.units.len() != REQUIRED_UNIT_PREFIXES.len() {
        return Err("UnexpectedUnit");
    }
    for unit in &receipt.units {
        if unit.active_state != "active" {
            return Err("UnitNotActive");
        }
        if unit.running_binary_sha256.is_none() {
            return Err("UnitImageUnreadable");
        }
        if !unit_runs(unit, own_binary_sha256) {
            return Err("UnitNotRunningThisBinary");
        }
    }
    match (receipt.boot_id.as_deref(), current_boot) {
        (Some(taken), Some(current)) if taken == current => {}
        _ => return Err("ReceiptFromAnotherBoot"),
    }
    if receipt.captured_unix > now.saturating_add(60)
        || now.saturating_sub(receipt.captured_unix) > MAX_RECEIPT_AGE_SECONDS
    {
        return Err("ReceiptNotFresh");
    }
    // The deployed binary must be the one that froze the campaign being verified: its identity,
    // recomputed from this binary's revision and the pinned hash, is the campaign's frozen source.
    let Some(campaign) = campaign else {
        return Err("ReceiptNotBoundToACampaign");
    };
    match super::host::source_identity_of(campaign.revision, own_binary_sha256) {
        Ok(identity) if identity == campaign.campaign_source_sha256 => Ok(()),
        _ => Err("DeployedBinaryIsNotTheCampaignsBuild"),
    }
}

/// G8's evidence: the newest receipt attests the deployment of the very binary doing this
/// verification (see `attested`).
#[cfg(test)]
pub fn deployment_attested(
    study: &Path,
    own_binary_sha256: &str,
    current_boot: Option<&str>,
    now: u64,
    campaign: Option<CampaignBinding<'_>>,
) -> bool {
    read_latest(study).is_some_and(|receipt| {
        attested(&receipt, own_binary_sha256, current_boot, now, campaign).is_ok()
    })
}

/// The validation receipt the review names is in the study as `nix-validation-<sha256>.log`, hashes to that, and is a
/// NixosConf validation receipt that passed the desktop system from a clean tree.
fn holds_validation_receipt(study: &Path, sha256: &str) -> Option<String> {
    let name = format!("nix-validation-{sha256}.log");
    crate::bounded_file::read_bounded(&study.join(name), 8 * 1024 * 1024)
        .ok()
        .filter(|bytes| stutter_core::hash::sha256_hex(bytes) == sha256)
        .and_then(|bytes| passed_validation(&bytes))
}

/// The commit a passing validation receipt is about.
fn passed_validation(bytes: &[u8]) -> Option<String> {
    let receipt = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
    let stages = receipt["stages"].as_array();
    let passed = receipt["result"] == "PASS"
        && receipt["clean_tree"] == true
        && receipt["desktop"] == true
        && matches!(receipt["mode"].as_str(), Some("affected" | "full" | "all"))
        && stages.is_some_and(|stages| {
            stages.iter().all(|stage| stage["result"] == "PASS")
                && stages.iter().any(|stage| stage["name"] == "desktop")
        });
    passed
        .then(|| receipt["commit"].as_str().map(str::to_owned))
        .flatten()
}

/// Whether these are the features a release is built with (`--features wayland-probe`), no more and no fewer.
fn release_features(labels: &[&str]) -> bool {
    labels == ["wayland-probe"]
}

/// G8's whole judgement: identity as above, and what the same receipt and the owner's review still lack.
pub fn deployment(
    study: &Path,
    own_binary_sha256: &str,
    current_boot: Option<&str>,
    now: u64,
    campaign: Option<CampaignBinding<'_>>,
) -> Deployment {
    let review =
        match super::newest_record::newest(study, "deploy-review-", |review: &DeployReview| {
            review.reviewed_unix
        }) {
            // A review dated ahead of now was not written about anything that had happened.
            super::newest_record::Newest::Found(review)
                if review.reviewed_unix <= now.saturating_add(60) =>
            {
                Some(review)
            }
            _ => None,
        };
    let mut validated = None;
    let review = review.map(|mut review: DeployReview| {
        validated = holds_validation_receipt(study, &review.nix_validation_receipt_sha256);
        if validated.is_none() {
            review.nix_validation_receipt_sha256.clear();
        }
        review
    });
    // One receipt, read once: identity and qualification are about the same capture.
    let receipt = read_latest(study);
    Deployment {
        identity: receipt.as_ref().is_some_and(|receipt| {
            attested(receipt, own_binary_sha256, current_boot, now, campaign).is_ok()
        }),
        missing: receipt.map(|receipt| {
            let mut missing = qualification::missing(&receipt, review.as_ref(), own_binary_sha256);
            // The validation is of the very configuration the running system was built from.
            if validated.is_some() && validated != receipt.configuration_revision {
                missing.push("NixValidationOfAnotherRevision");
            }
            // The process judging is the attested binary, so what it was built with is what was deployed.
            if !release_features(&crate::metadata::build_feature_labels()) {
                missing.push("BinaryNotBuiltWithTheReleaseFeatures");
            }
            missing
        }),
    }
}

/// The campaign's own record of the binary that started it, written once beside its intent: what later evidence is held
/// against, rather than the binary an evidence file names for itself.
pub const CAMPAIGN_BINARY_FILE: &str = "campaign-binary.json";

/// Record the running binary and its embedded revision for the campaign in `campaign`. An existing record must say the
/// same: a campaign resumed by another build is refused rather than re-labelled.
pub fn record_campaign_binary(campaign: &std::fs::File, uid: u32) -> anyhow::Result<()> {
    let Some(binary) = own_binary_sha256() else {
        return Ok(());
    };
    let bytes = serde_json::to_vec(
        &serde_json::json!({ "revision": env!("STUTTER_GIT_REV"), "binary_sha256": binary }),
    )?;
    match crate::autotune::research::report_store::write_new(campaign, CAMPAIGN_BINARY_FILE, &bytes)
    {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            let recorded = crate::autotune::research::report_store::read_private(
                campaign,
                CAMPAIGN_BINARY_FILE,
                uid,
            )?;
            anyhow::ensure!(
                recorded == bytes,
                "the campaign was started by another build"
            );
            Ok(())
        }
        other => other,
    }
}

/// The binary the campaign recorded at its start, only if that record is the one the intent froze: its revision and
/// hash must give the intent's source identity.
pub fn campaign_binary(campaign: &std::fs::File, uid: u32, source_sha256: &str) -> Option<String> {
    let bytes =
        crate::autotune::research::report_store::read_private(campaign, CAMPAIGN_BINARY_FILE, uid)
            .ok()?;
    let record: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let binary = record["binary_sha256"].as_str()?;
    let identity =
        crate::autotune::research::host::source_identity_of(record["revision"].as_str()?, binary)
            .ok()?;
    (identity == source_sha256).then(|| binary.to_owned())
}

/// The source identity a campaign started by this very build would freeze.
#[cfg(test)]
pub fn own_source_identity() -> String {
    crate::autotune::research::host::source_identity_of(
        env!("STUTTER_GIT_REV"),
        &own_binary_sha256().unwrap_or_default(),
    )
    .unwrap_or_default()
}

/// The hash of the running executable (`/proc/self/exe`), `None` when it cannot be read. It cannot change while the
/// process runs, so it is read once.
pub fn own_binary_sha256() -> Option<String> {
    static OWN: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    OWN.get_or_init(read_own_binary).clone()
}

fn read_own_binary() -> Option<String> {
    let mut bytes = Vec::new();
    std::fs::File::open("/proc/self/exe")
        .ok()?
        .take(MAX_BINARY_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(stutter_core::hash::sha256_hex(&bytes))
}

#[cfg(test)]
#[path = "deploy_receipt_tests.rs"]
pub(in crate::autotune::research) mod tests;
