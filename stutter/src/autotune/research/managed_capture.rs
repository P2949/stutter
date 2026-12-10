//! Managed frame capture as a declared research factor (Audit 37 section 3).
//!
//! A frozen intent may declare one versioned instrumentation contract. Every arm of that intent is then instrumented
//! the same way, so the comparison stays comparable: the existing dispatcher composes the contract's environment into
//! the arm (no second launcher, no undeclared layer, no caller-chosen path), the capture directory is created for the
//! attempt under the study's own capture root by the existing `game_run::create_capture_dir`, and MangoHud is pointed
//! at it by the existing `game_run::mangohud_config`. Once the game process is sighted, the directory is bound to that
//! exact process by the same `LaunchRecord` the resident frame source authenticates. After the attempt the producer is
//! authenticated: the record names the attempt's own process, exactly one frame log exists, it is a confined file of
//! the user's that was written during the attempt, and its whole frame population parses. Without a contract nothing
//! changes: ordinary native studies stay uninstrumented, and a layer that appears in them is still a failure.
use std::{
    collections::BTreeMap,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::instrumentation_layers::InstrumentationLayer;

/// The directory, beside the study's `compatdata`, under which each instrumented attempt gets its own capture.
pub const CAPTURE_ROOT_NAME: &str = "capture";
/// The largest frame log read back (a benchmark run logs well under this).
const MAX_FRAME_LOG_BYTES: u64 = 256 * 1024 * 1024;

/// What a frozen intent declares about instrumentation. Absent: no arm is instrumented.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstrumentationContractV1 {
    pub version: u32,
    pub producer: CaptureProducer,
}

/// The frame producers a contract may declare.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureProducer {
    /// MangoHud's per-frame CSV log, every frame (`log_interval=0`), started at once.
    MangoHudFrameLog,
}

impl CaptureProducer {
    /// The one layer a capture by this producer may find in the game.
    pub fn layer(self) -> InstrumentationLayer {
        match self {
            Self::MangoHudFrameLog => InstrumentationLayer::MangoHud,
        }
    }
}

impl InstrumentationContractV1 {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.version == 1,
            "unsupported instrumentation contract version {}",
            self.version
        );
        Ok(())
    }
}

/// One attempt's capture: the contract it runs under and the directory created for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttemptCaptureV1 {
    pub contract: InstrumentationContractV1,
    pub capture_id: String,
    pub dir: PathBuf,
}

/// The authenticated producer of one attempt's frames, sealed into its completion.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedCaptureRecordV1 {
    pub contract: InstrumentationContractV1,
    pub capture_id: String,
    /// The frame log's file name inside the capture directory.
    pub frame_log: String,
    pub frame_log_sha256: String,
    pub frames: u64,
    /// The game process the capture directory was bound to.
    pub pid: u32,
    pub start_ticks: u64,
}

/// The study's capture root, from the study's `compatdata` root.
pub fn study_capture_root(study_compat_data: &Path) -> anyhow::Result<PathBuf> {
    study_compat_data
        .parent()
        .map(|study| study.join(CAPTURE_ROOT_NAME))
        .ok_or_else(|| anyhow::anyhow!("the study compatdata root has no study directory"))
}

/// The arm environment the contract adds, and nothing else.
pub fn capture_env(
    contract: &InstrumentationContractV1,
    dir: &Path,
) -> anyhow::Result<BTreeMap<String, String>> {
    contract.validate()?;
    match contract.producer {
        CaptureProducer::MangoHudFrameLog => Ok(BTreeMap::from([
            ("MANGOHUD".to_owned(), "1".to_owned()),
            (
                "MANGOHUD_CONFIG".to_owned(),
                crate::game_run::mangohud_config(None, dir)?,
            ),
        ])),
    }
}

/// Creates the attempt's own capture directory under the study's capture root.
pub fn prepare(
    contract: &InstrumentationContractV1,
    study_compat_data: &Path,
    uid: u32,
) -> anyhow::Result<(AttemptCaptureV1, BTreeMap<String, String>)> {
    contract.validate()?;
    let root = study_capture_root(study_compat_data)?;
    let (capture_id, dir) = crate::game_run::create_capture_dir(&root, uid)?;
    let env = capture_env(contract, &dir)?;
    Ok((
        AttemptCaptureV1 {
            contract: *contract,
            capture_id,
            dir,
        },
        env,
    ))
}

/// Binds the capture directory to the attempt's exact game process (written once; a second binding is refused).
pub fn bind_process(
    capture: &AttemptCaptureV1,
    uid: u32,
    boot_id: &str,
    pid: u32,
    start_ticks: u64,
) -> anyhow::Result<()> {
    crate::game_run::write_record(
        &capture.dir,
        &crate::game_run::LaunchRecord {
            launch_id: capture.capture_id.clone(),
            boot_id: boot_id.to_owned(),
            uid,
            pid,
            start_ticks,
            argv: Vec::new(),
            mangohud_requested: true,
        },
    )
}

/// The frame logs in a capture directory: regular `.csv` files that are not MangoHud's summaries.
fn frame_logs(dir: &Path) -> anyhow::Result<Vec<String>> {
    let mut logs = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            anyhow::bail!("a capture entry name is not UTF-8");
        };
        if name.ends_with(".csv") && !name.contains("summary") {
            logs.push(name);
        }
    }
    logs.sort();
    Ok(logs)
}

/// Authenticates the producer of an attempt's frames: the capture is bound to exactly `pid`/`start_ticks` of `uid` on
/// `boot_id`, holds exactly one frame log, written by the user no earlier than the attempt started, read through the
/// confined directory and unchanged while read, and its whole frame population parses.
pub fn authenticate(
    capture: &AttemptCaptureV1,
    uid: u32,
    boot_id: &str,
    (pid, start_ticks): (u32, u64),
    started_unix_seconds: i64,
) -> anyhow::Result<ManagedCaptureRecordV1> {
    let record = crate::game_run::read_launch_record(&capture.dir, uid)?;
    anyhow::ensure!(
        record.launch_id == capture.capture_id
            && record.boot_id == boot_id
            && record.uid == uid
            && record.pid == pid
            && record.start_ticks == start_ticks,
        "the capture is bound to another process, user or boot"
    );
    let logs = frame_logs(&capture.dir)?;
    let [name] = logs.as_slice() else {
        anyhow::bail!(
            "the capture holds {} frame logs, not exactly one",
            logs.len()
        );
    };
    let confined = crate::telemetry::session::ConfinedDir::open(&capture.dir, uid)
        .map_err(|error| anyhow::anyhow!("the capture directory is unsafe: {error:?}"))?;
    let (file, identity) = confined
        .open_file(name)
        .map_err(|error| anyhow::anyhow!("the frame log is unsafe: {error:?}"))?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.is_file() && meta.uid() == uid && meta.nlink() == 1 && meta.mode() & 0o022 == 0,
        "the frame log is not a private file of the user's"
    );
    anyhow::ensure!(
        meta.mtime() >= started_unix_seconds,
        "the frame log was last written before the attempt started"
    );
    anyhow::ensure!(
        meta.len() <= MAX_FRAME_LOG_BYTES,
        "the frame log is larger than the read-back limit"
    );
    let mut bytes = Vec::new();
    file.take(MAX_FRAME_LOG_BYTES + 1).read_to_end(&mut bytes)?;
    let after = std::fs::symlink_metadata(capture.dir.join(name))?;
    anyhow::ensure!(
        bytes.len() as u64 == meta.len()
            && after.dev() == identity.dev
            && after.ino() == identity.ino
            && after.len() == meta.len(),
        "the frame log changed while it was read"
    );
    let population = crate::mangohud::frame_population(&bytes)?;
    anyhow::ensure!(
        population.complete(),
        "the frame log's population is incomplete: {population:?}"
    );
    Ok(ManagedCaptureRecordV1 {
        contract: capture.contract,
        capture_id: capture.capture_id.clone(),
        frame_log: name.clone(),
        frame_log_sha256: stutter_core::hash::sha256_hex(&bytes),
        frames: population.frames,
        pid,
        start_ticks,
    })
}

/// Settles an attempt's declared capture into its completion: the declared layer must have run in the game, the
/// capture must have been bound to it, and the producer must authenticate. Without a declared capture nothing changes.
/// The error is the attempt's integrity failure code.
pub(crate) fn settle(
    capture: Option<AttemptCaptureV1>,
    bound: bool,
    completion: &mut super::cyberpunk::CyberpunkBenchmarkCompletion,
) -> Result<(), &'static str> {
    let Some(capture) = capture else {
        return Ok(());
    };
    let loaded = completion.loaded_runtime.as_ref().is_some_and(|runtime| {
        runtime.instrumentation_state()
            == super::loaded_runtime::InstrumentationObservation::Observed
    });
    if !loaded || !bound {
        return Err("ManagedCaptureProducerAbsent");
    }
    // The declared producer and nothing beside it: another overlay changes what was measured (PLAN T-04).
    if completion
        .loaded_runtime
        .as_ref()
        .is_some_and(|runtime| !runtime.only_layer(capture.contract.producer.layer()))
    {
        return Err("ManagedCaptureForeignLayer");
    }
    let boot =
        crate::telemetry::identity::read_boot_id().map_err(|_| "ManagedCaptureUnauthenticated")?;
    let started = i64::try_from(completion.started_unix_nanos / 1_000_000_000).unwrap_or(i64::MAX);
    let record = authenticate(
        &capture,
        completion.process.uid,
        &boot,
        (
            completion.process.pid.as_u32(),
            completion.process.start_ticks,
        ),
        started,
    )
    .map_err(|_| "ManagedCaptureUnauthenticated")?;
    completion.managed_capture = Some(record);
    Ok(())
}

#[cfg(test)]
#[path = "managed_capture_tests.rs"]
mod tests;
