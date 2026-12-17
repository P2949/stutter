//! The raw witness of one qualification run (A45-04, A48-03). A witnessed receipt (procedure 2) names, for every run, one
//! capture file of timed samples bound to the boot, the game process, the GPU and the configuration read before and after.
//! Every exposure figure is derived from that file; nothing about it is taken from a summary or a label. A legacy receipt
//! (procedure 1) has no captures: it stays preliminary evidence and never authorizes a long session.

use std::path::Path;

use serde::{Deserialize, Serialize};
use stutter_core::ids::Pid;

use super::{
    gpu_bounded_read::read_regular_bounded,
    gpu_qualification::{Receipt, RunRecord},
};

/// The procedure whose runs carry captures.
pub const WITNESSED_PROCEDURE: u32 = 2;
pub const CAPTURE_SCHEMA: u32 = 1;
/// The longest gap between two samples that still counts as one continuous exposure.
pub const MAX_EXPOSURE_GAP_SECONDS: u64 = 5;
/// The share of an interval the game's own GPU engine must be busy for the interval to count as loaded.
pub const LOADED_GFX_PERCENT: u64 = 50;
pub const MAX_CAPTURE_SAMPLES: usize = 100_000;
pub const MAX_CAPTURE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunFacts {
    /// A plain file name beside the receipt's other evidence, and the SHA-256 of its bytes.
    pub capture_file: String,
    pub capture_sha256: String,
}

/// One reading. A value that could not be read is absent, never zero.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    /// Milliseconds since boot, suspend included.
    pub boot_ms: u64,
    /// Cumulative GPU graphics-engine time of the game process on the qualified device.
    pub gfx_ns: Option<u64>,
    pub power_uw: Option<u64>,
    pub junction_millic: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Capture {
    pub schema: u32,
    pub run_id: String,
    pub boot_id: String,
    pub pid: Pid,
    pub start_ticks: u64,
    pub pci_slot: String,
    pub game_app_id: u32,
    pub game_build: String,
    pub tool: String,
    /// The configuration fingerprint read before the first sample and after the last.
    pub config_pre: String,
    pub config_post: String,
    /// One wall-clock reading and the boot time it was taken at; every sample is placed by this pair.
    pub anchor_unix: u64,
    pub anchor_boot_ms: u64,
    pub samples: Vec<Sample>,
}

impl Capture {
    fn unix_of(&self, boot_ms: u64) -> Option<u64> {
        Some(
            self.anchor_unix
                .saturating_add(boot_ms.checked_sub(self.anchor_boot_ms)? / 1000),
        )
    }

    /// The wall-clock seconds of the first and the last sample.
    pub fn window(&self) -> Option<(u64, u64)> {
        Some((
            self.unix_of(self.samples.first()?.boot_ms)?,
            self.unix_of(self.samples.last()?.boot_ms)?,
        ))
    }

    /// The longest stretch over which every interval was short, fully read and loaded, in whole seconds. An unread
    /// counter, a counter that went backwards, a gap or an idle interval ends the stretch.
    pub fn loaded_seconds(&self) -> u64 {
        let (mut longest, mut current) = (0_u64, 0_u64);
        for pair in self.samples.windows(2) {
            let elapsed = pair[1].boot_ms.saturating_sub(pair[0].boot_ms);
            let busy = pair[0]
                .gfx_ns
                .zip(pair[1].gfx_ns)
                .and_then(|(before, after)| after.checked_sub(before));
            let loaded = elapsed > 0
                && elapsed <= MAX_EXPOSURE_GAP_SECONDS * 1000
                && busy.is_some_and(|busy| {
                    // More engine time than twice the wall time is a counter that jumped, not load.
                    busy >= elapsed.saturating_mul(1_000_000 / 100 * LOADED_GFX_PERCENT)
                        && busy <= elapsed.saturating_mul(2_000_000)
                });
            current = if loaded { current + elapsed } else { 0 };
            longest = longest.max(current);
        }
        longest / 1000
    }
}

/// The capture a witnessed run names, checked against the run and the receipt that claim it.
pub fn capture_of(
    receipt: &Receipt,
    run: &RunRecord,
    evidence_dir: &Path,
) -> Result<Capture, &'static str> {
    let facts = run.facts.as_ref().ok_or("a witnessed run has no capture")?;
    let name = Path::new(&facts.capture_file);
    if name.components().count() != 1 || facts.capture_file.contains('/') {
        return Err("a capture name is not a plain file name");
    }
    let bytes = read_regular_bounded(&evidence_dir.join(name), MAX_CAPTURE_BYTES)
        .ok()
        .flatten()
        .ok_or("a capture is missing, unreadable or oversized")?;
    if stutter_core::hash::sha256_hex(&bytes) != facts.capture_sha256 {
        return Err("a capture changed");
    }
    let capture: Capture =
        serde_json::from_slice(&bytes).map_err(|_| "a capture is not a typed capture")?;
    if capture.schema != CAPTURE_SCHEMA
        || capture.run_id != run.id
        || capture.boot_id != run.boot_id
        || capture.pid.as_u32() == 0
    {
        return Err("a capture is of another run, boot or process");
    }
    if capture.config_pre != receipt.config_fingerprint
        || capture.config_post != receipt.config_fingerprint
        || capture.pci_slot != receipt.config.pci_slot
    {
        return Err("a run's configuration or device differs from the qualified one");
    }
    if capture.game_app_id != receipt.envelope.game_app_id
        || capture.game_build != receipt.envelope.game_build
        || !receipt.envelope.proton_sources.contains(&capture.tool)
    {
        return Err("a capture is of another game, build or tool");
    }
    if capture.samples.len() < 2
        || capture.samples.len() > MAX_CAPTURE_SAMPLES
        || capture
            .samples
            .windows(2)
            .any(|pair| pair[1].boot_ms <= pair[0].boot_ms)
    {
        return Err("a capture's samples are too few, too many or out of order");
    }
    if capture.window() != Some((run.started_unix, run.ended_unix)) {
        return Err("a run's window is not the one its capture shows");
    }
    Ok(capture)
}

#[cfg(test)]
#[path = "gpu_qualification_facts_tests.rs"]
mod tests;
