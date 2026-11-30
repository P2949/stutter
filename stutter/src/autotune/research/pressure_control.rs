//! The owned-pressure control that must stand beside a justified "no action" result (PLAN G5). When the
//! controller correctly sees no eligible CPU pressure and abstains, that abstention only means something
//! if the same binary is shown to act when pressure does exist. The control is a bounded load the
//! campaign itself owns, applied while the real runtime observes it: enough scoped events, runnable
//! latency visibly worse under the load than before it, the supported action applied, and then restored.
//! This module is the contract and the independent reader: the receipt is rebuilt from the control's raw record
//! (`pressure_evidence`); running the control is a physical run.

use serde::{Deserialize, Serialize};

/// The campaign-owned bounded load itself.
#[path = "owned_load.rs"]
pub(crate) mod owned_load;
/// The record bound to its study's own sealed files.
#[path = "pressure_binding.rs"]
pub(crate) mod pressure_binding;
/// The raw record of the control and the receipt rebuilt from it.
#[path = "pressure_evidence.rs"]
pub(crate) mod pressure_evidence;
/// The control's tick-driven order of events, and the record built from what it and the controller did.
#[path = "pressure_session.rs"]
pub(crate) mod pressure_session;

pub use owned_load::LoadRecord;
pub use pressure_evidence::{EVIDENCE_FILE, PressureControlEvidence, reconstruct};

/// The file, beside the campaign's other private records, holding the receipt.
pub const FILE: &str = "pressure-control.json";
/// The largest control file read.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Fewer scoped events than this cannot show a latency difference.
pub const MIN_EVENTS: u64 = 1000;
/// A receipt older than this does not describe the deployed binary.
pub const MAX_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PressureControlReceipt {
    pub schema: u32,
    pub binary_sha256: String,
    pub captured_unix: u64,
    /// The load was started and stopped by the campaign, not found on the machine.
    pub load_owned_by_campaign: bool,
    pub scoped_events: u64,
    pub baseline_runnable_p95_ms: f64,
    pub loaded_runnable_p95_ms: f64,
    pub action_applied: bool,
    pub restored_independently: bool,
}

/// Why the receipt cannot stand for the control now, or `Ok`: its content first, its age only after that.
pub fn attested(
    receipt: &PressureControlReceipt,
    own_binary_sha256: &str,
    now: u64,
) -> Result<(), &'static str> {
    valid(receipt, own_binary_sha256)?;
    fresh(receipt, now)
}

/// Whether the receipt still describes the deployed binary. `PressureControlNotFresh` is only about age, so a reader of
/// historical evidence may set it aside: everything else has already been checked.
fn fresh(receipt: &PressureControlReceipt, now: u64) -> Result<(), &'static str> {
    if receipt.captured_unix > now.saturating_add(60) {
        return Err("PressureControlFromTheFuture");
    }
    if now.saturating_sub(receipt.captured_unix) > MAX_AGE_SECONDS {
        return Err("PressureControlNotFresh");
    }
    Ok(())
}

/// Why the receipt's content cannot stand for a control by this binary, whenever it was captured.
fn valid(receipt: &PressureControlReceipt, own_binary_sha256: &str) -> Result<(), &'static str> {
    if receipt.schema != 1 {
        return Err("PressureControlSchemaUnsupported");
    }
    if receipt.binary_sha256 != own_binary_sha256 {
        return Err("PressureControlForAnotherBinary");
    }
    if !receipt.load_owned_by_campaign {
        return Err("PressureNotOwnedByCampaign");
    }
    if receipt.scoped_events < MIN_EVENTS {
        return Err("PressureControlTooFewEvents");
    }
    let (base, loaded) = (
        receipt.baseline_runnable_p95_ms,
        receipt.loaded_runnable_p95_ms,
    );
    if !(base.is_finite() && loaded.is_finite() && base > 0.0 && loaded > base) {
        return Err("PressureNotObserved");
    }
    if !receipt.action_applied {
        return Err("PressureControlActionNotApplied");
    }
    if !receipt.restored_independently {
        return Err("PressureControlNotRestored");
    }
    Ok(())
}

/// One file of the campaign directory, opened through it without following a link and measured on the open descriptor:
/// `None` when it is not there, and an error when it is not a small regular file.
fn read_in(folder: &std::fs::File, name: &str) -> Result<Option<Vec<u8>>, &'static str> {
    let file = match crate::syscall::openat_nofollow(std::os::fd::AsFd::as_fd(folder), name) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err("PressureControlUnusable"),
    };
    let meta = file.metadata().map_err(|_| "PressureControlUnusable")?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return Err("PressureControlUnusable");
    }
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(
        &mut std::io::Read::take(file, MAX_FILE_BYTES + 1),
        &mut bytes,
    )
    .map_err(|_| "PressureControlUnusable")?;
    Ok(Some(bytes))
}

/// Replay a control study's sealed record: it is this campaign's, measured inside its authorization, cut from the
/// study's own sealed files, and measured by the binary the campaign recorded at its start. Whether that is the binary deployed now,
/// and how old it is, are the verdict's questions (`status`), not the study's.
pub fn replay(
    study: &std::fs::File,
    uid: u32,
    campaign: &crate::autotune::research::ResearchIntentV1,
    campaign_binary: &str,
) -> Result<(), &'static str> {
    let Some(bytes) = read_in(study, EVIDENCE_FILE)? else {
        return Err("NoPressureControl");
    };
    let evidence: PressureControlEvidence =
        serde_json::from_slice(&bytes).map_err(|_| "PressureControlUnusable")?;
    let digest = campaign.digest().map_err(|_| "PressureControlUnusable")?;
    if evidence.campaign_sha256 != digest || evidence.boot_id != campaign.boot_id {
        return Err("PressureControlForAnotherCampaign");
    }
    let derived = reconstruct(&evidence)?;
    // Held to the binary the campaign recorded, not to the one the record names for itself.
    valid(&derived, campaign_binary)?;
    during(
        &evidence,
        (campaign.issued_unix_seconds, campaign.deadline_unix_seconds),
    )?;
    pressure_binding::bound_to_study(study, uid, &evidence)
}

/// Measured while the campaign was authorized, and captured only after its load had stopped.
fn during(
    evidence: &PressureControlEvidence,
    (issued_unix, deadline_unix): (u64, u64),
) -> Result<(), &'static str> {
    if evidence.load.started_unix < issued_unix
        || evidence.captured_unix < evidence.load.stopped_unix
        || evidence.captured_unix > deadline_unix
    {
        return Err("PressureControlOutsideTheCampaign");
    }
    Ok(())
}

/// The campaign's positive control: `Ok` when any of its study directories holds a record that attests, the first
/// refusal when records exist and none does, and `NoPressureControl` when there is none. Each receipt is derived from
/// its record (the load's lifecycle, the populations before and under it, the gate's receipt and the
/// worker's export), never read as a claim; a receipt written beside it must say exactly what the record supports.
pub fn status(
    campaign: &std::fs::File,
    campaign_sha256: &str,
    window: (u64, u64),
    own_binary_sha256: &str,
    now: u64,
) -> Result<(), &'static str> {
    let studies =
        match crate::syscall::openat_dir_nofollow(std::os::fd::AsFd::as_fd(campaign), "studies") {
            Ok(studies) => std::fs::File::from(studies),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("NoPressureControl");
            }
            Err(_) => return Err("PressureControlUnusable"),
        };
    let entries = std::fs::read_dir(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&studies)
    ))
    .map_err(|_| "PressureControlUnusable")?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_unstable();
    let mut refusal = None;
    for name in names {
        let study = crate::syscall::openat_dir_nofollow(std::os::fd::AsFd::as_fd(&studies), &name)
            .map(std::fs::File::from)
            .map_err(|_| "PressureControlUnusable")?;
        match status_of(&study, campaign_sha256, window, own_binary_sha256, now) {
            Ok(()) => return Ok(()),
            Err("NoPressureControl") => {}
            Err(reason) => refusal = refusal.or(Some(reason)),
        }
    }
    Err(refusal.unwrap_or("NoPressureControl"))
}

/// The status of the control recorded in one study directory.
fn status_of(
    folder: &std::fs::File,
    campaign_sha256: &str,
    window: (u64, u64),
    own_binary_sha256: &str,
    now: u64,
) -> Result<(), &'static str> {
    let Some(bytes) = read_in(folder, EVIDENCE_FILE)? else {
        return Err("NoPressureControl");
    };
    let evidence: PressureControlEvidence =
        serde_json::from_slice(&bytes).map_err(|_| "PressureControlUnusable")?;
    if evidence.campaign_sha256 != campaign_sha256 {
        return Err("PressureControlForAnotherCampaign");
    }
    let derived = reconstruct(&evidence)?;
    if let Some(stated) = read_in(folder, FILE)? {
        let stated: PressureControlReceipt =
            serde_json::from_slice(&stated).map_err(|_| "PressureControlUnusable")?;
        if stated != derived {
            return Err("PressureControlNotFromEvidence");
        }
    }
    valid(&derived, own_binary_sha256)?;
    during(&evidence, window)?;
    fresh(&derived, now)
}

#[cfg(test)]
#[path = "pressure_control_tests.rs"]
mod tests;
