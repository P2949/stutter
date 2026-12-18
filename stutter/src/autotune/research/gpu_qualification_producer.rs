//! Writes the evidence `gpu_qualification` verifies (A48-03). `capture` watches a game the owner is already running and
//! records timed readings; `assemble` turns captures into a sealed receipt and reports what the verifier makes of it.
//! Read-only towards the machine: no setting is written, no load is started and nothing is installed.

use std::{collections::BTreeMap, io::Read, path::Path};

use stutter_core::ids::Pid;

use super::{
    deploy_receipt::process_start_ticks,
    gpu_qualification::{
        CONTINUOUS_STRATUM, ConfigIdentity, Envelope, IdentityError, JournalCoverage, Receipt,
        Replay, RunRecord, Status, reconstruct, verify,
    },
    gpu_qualification_facts::{
        CAPTURE_SCHEMA, Capture, MAX_CAPTURE_SAMPLES, RunFacts, Sample, WITNESSED_PROCEDURE,
    },
};

const MAX_FDINFO_BYTES: u64 = 16 * 1024;

fn number_at(path: &Path) -> Option<i64> {
    let mut text = String::new();
    std::fs::File::open(path)
        .ok()?
        .take(64)
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok()
}

/// The graphics-engine nanoseconds the process has used on the device, summed once per DRM client. `None` when the
/// process holds no client of that device or its files cannot be read.
pub fn process_gfx_ns(proc_root: &Path, pid: u32, pci_slot: &str) -> Option<u64> {
    let mut clients = BTreeMap::new();
    for entry in std::fs::read_dir(proc_root.join(pid.to_string()).join("fdinfo")).ok()? {
        let mut text = String::new();
        // A descriptor closed since the listing is not a DRM client that can be missed.
        let Ok(file) = std::fs::File::open(entry.ok()?.path()) else {
            continue;
        };
        if file
            .take(MAX_FDINFO_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            continue;
        }
        let field = |key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .map(str::trim)
        };
        if field("drm-pdev:") != Some(pci_slot) {
            continue;
        }
        let (Some(client), Some(gfx)) = (field("drm-client-id:"), field("drm-engine-gfx:")) else {
            continue;
        };
        let gfx: u64 = gfx.strip_suffix(" ns")?.parse().ok()?;
        clients.insert(client.to_owned(), gfx);
    }
    (!clients.is_empty()).then(|| clients.values().sum())
}

fn hwmon_number(device: &Path, names: &[&str]) -> Option<i64> {
    let mut hwmons = std::fs::read_dir(device.join("hwmon")).ok()?;
    let hwmon = hwmons.next()?.ok()?.path();
    if hwmons.next().is_some() {
        return None;
    }
    names.iter().find_map(|name| number_at(&hwmon.join(name)))
}

/// One clock reading: wall-clock seconds and milliseconds since boot.
pub type Clock<'a> = &'a mut dyn FnMut() -> Option<(u64, u64)>;

pub fn host_clock() -> Option<(u64, u64)> {
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let (seconds, hundredths) = uptime.split_whitespace().next()?.split_once('.')?;
    let boot_ms = seconds.parse::<u64>().ok()? * 1000 + hundredths.parse::<u64>().ok()? * 10;
    Some((unix, boot_ms))
}

pub struct CaptureRequest<'a> {
    pub run_id: String,
    pub pid: Pid,
    pub seconds: u64,
    pub game_app_id: u32,
    pub game_build: String,
    pub tool: String,
    pub boot_id: String,
    pub proc_root: &'a Path,
    pub device: &'a Path,
}

/// Sample once a second for the requested time. The capture ends early when the process is no longer the same
/// incarnation; what was read until then stands.
pub fn capture(
    request: &CaptureRequest<'_>,
    identity: &dyn Fn() -> Result<ConfigIdentity, IdentityError>,
    clock: Clock<'_>,
    wait: &mut dyn FnMut(),
) -> anyhow::Result<Capture> {
    let CaptureRequest {
        pid,
        proc_root,
        device,
        ..
    } = *request;
    let pid = pid.as_u32();
    anyhow::ensure!(
        request.seconds > 0 && request.seconds < MAX_CAPTURE_SAMPLES as u64,
        "the capture length is out of range"
    );
    let start_ticks = process_start_ticks(pid, proc_root)
        .ok_or_else(|| anyhow::anyhow!("process {pid} is not running"))?;
    let before = identity().map_err(|error| anyhow::anyhow!("{error}"))?;
    let pci_slot = before.pci_slot.clone();
    anyhow::ensure!(
        process_gfx_ns(proc_root, pid, &pci_slot).is_some(),
        "process {pid} has no readable GPU client on {pci_slot}"
    );
    let (anchor_unix, anchor_boot_ms) =
        clock().ok_or_else(|| anyhow::anyhow!("the clock cannot be read"))?;
    let end_boot_ms = anchor_boot_ms + request.seconds * 1000;
    let mut samples: Vec<Sample> = Vec::new();
    while samples.len() < MAX_CAPTURE_SAMPLES {
        let Some((_, boot_ms)) = clock() else { break };
        if process_start_ticks(pid, proc_root) != Some(start_ticks) {
            break;
        }
        if samples.last().is_none_or(|last| boot_ms > last.boot_ms) {
            samples.push(Sample {
                boot_ms,
                gfx_ns: process_gfx_ns(proc_root, pid, &pci_slot),
                power_uw: hwmon_number(device, &["power1_average", "power1_input"])
                    .and_then(|value| u64::try_from(value).ok()),
                junction_millic: hwmon_number(device, &["temp2_input"]),
            });
        }
        if boot_ms >= end_boot_ms {
            break;
        }
        wait();
    }
    let after = identity().map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Capture {
        schema: CAPTURE_SCHEMA,
        run_id: request.run_id.clone(),
        boot_id: request.boot_id.clone(),
        pid: request.pid,
        start_ticks,
        pci_slot,
        game_app_id: request.game_app_id,
        game_build: request.game_build.clone(),
        tool: request.tool.clone(),
        config_pre: before.fingerprint(),
        config_post: after.fingerprint(),
        anchor_unix,
        anchor_boot_ms,
        samples,
    })
}

/// One run to assemble: its capture file and, for a benchmark run, the benchmark's own summary beside it. A run with
/// no summary is a continuous stretch of ordinary play.
pub struct RunInput {
    pub capture_file: String,
    pub summary_file: Option<String>,
}

fn hashed(dir: &Path, name: &str) -> anyhow::Result<(Vec<u8>, String)> {
    anyhow::ensure!(
        Path::new(name).components().count() == 1 && !name.contains('/'),
        "{name} is not a plain file name"
    );
    let bytes = super::gpu_bounded_read::read_regular_bounded(
        &dir.join(name),
        super::gpu_qualification_facts::MAX_CAPTURE_BYTES,
    )
    .ok()
    .flatten()
    .ok_or_else(|| anyhow::anyhow!("{name} is missing, unreadable or oversized"))?;
    let digest = stutter_core::hash::sha256_hex(&bytes);
    Ok((bytes, digest))
}

/// Build and seal a witnessed receipt from the files in `dir`, and verify it as the launch gate would. Every number
/// comes from the files; a receipt the verifier refuses says so in its own claimed outcome.
pub fn assemble(
    dir: &Path,
    config: &ConfigIdentity,
    inputs: &[RunInput],
    now_unix: u64,
    replay: Replay<'_>,
) -> anyhow::Result<(Receipt, Status)> {
    let mut runs = Vec::new();
    let mut envelope: Option<Envelope> = None;
    for input in inputs {
        let (bytes, capture_sha256) = hashed(dir, &input.capture_file)?;
        let capture: Capture = serde_json::from_slice(&bytes)?;
        let (started_unix, ended_unix) = capture
            .window()
            .ok_or_else(|| anyhow::anyhow!("{} has no samples", input.capture_file))?;
        let envelope = envelope.get_or_insert_with(|| Envelope {
            game_app_id: capture.game_app_id,
            game_build: capture.game_build.clone(),
            proton_sources: Vec::new(),
            max_attempt_seconds: 0,
            long_session: false,
        });
        if !envelope.proton_sources.contains(&capture.tool) {
            envelope.proton_sources.push(capture.tool.clone());
        }
        envelope.max_attempt_seconds = envelope.max_attempt_seconds.max(u32::try_from(
            ended_unix
                .checked_sub(started_unix)
                .ok_or_else(|| anyhow::anyhow!("{} ends before it starts", input.capture_file))?,
        )?);
        let (stratum, evidence_file, evidence_sha256) = match &input.summary_file {
            Some(name) => ("native-benchmark", name.clone(), hashed(dir, name)?.1),
            None => (
                CONTINUOUS_STRATUM,
                input.capture_file.clone(),
                capture_sha256.clone(),
            ),
        };
        runs.push(RunRecord {
            id: capture.run_id.clone(),
            stratum: stratum.to_owned(),
            boot_id: capture.boot_id.clone(),
            started_unix,
            ended_unix,
            clean: false,
            evidence_file,
            evidence_sha256,
            facts: Some(RunFacts {
                capture_file: input.capture_file.clone(),
                capture_sha256,
            }),
        });
    }
    let envelope = envelope.ok_or_else(|| anyhow::anyhow!("no runs were given"))?;
    let from_unix = runs.iter().map(|run| run.started_unix).min().unwrap_or(0);
    let journal = replay(from_unix);
    // A run is clean only if the journal, read now over every run, holds no GPU fault.
    for run in &mut runs {
        run.clean = journal == Ok(0);
    }
    let mut receipt = Receipt {
        schema: super::gpu_qualification::SCHEMA_VERSION,
        procedure: WITNESSED_PROCEDURE,
        created_unix: now_unix,
        config: config.clone(),
        config_fingerprint: config.fingerprint(),
        envelope,
        runs,
        sustained_seconds: 0,
        journal: JournalCoverage {
            from_unix,
            to_unix: now_unix,
            readable: journal.is_ok(),
            fatal_events: journal.unwrap_or(0),
        },
        restore_proven: false,
        claimed_outcome: "passed".to_owned(),
        record_sha256: String::new(),
    };
    // `capture_of` inside the reconstruction holds every capture to one unchanged configuration.
    match reconstruct(&receipt, dir) {
        Ok(facts) => {
            receipt.sustained_seconds = facts.sustained_seconds;
            receipt.restore_proven = true;
        }
        Err(why) => receipt.claimed_outcome = format!("refused: {why}"),
    }
    receipt.seal_record();
    let bytes = serde_json::to_vec(&receipt)?;
    let status = verify(
        Some(&bytes),
        &Ok(config.clone()),
        now_unix,
        dir,
        None,
        replay,
    );
    if !status.is_qualified() && receipt.claimed_outcome == "passed" {
        receipt.claimed_outcome = format!("refused: {}", status.code());
        receipt.seal_record();
    }
    Ok((receipt, status))
}

#[cfg(test)]
#[path = "gpu_qualification_producer_tests.rs"]
mod tests;
