//! GPU reset evidence for the research launch guard. A game can hang the GPU ring; the kernel then
//! resets the whole device, which on this desktop kills the compositor and the user's session. The
//! guard cannot prevent the hang, but it refuses to start a game after one (the device is in a
//! fragile state) and aborts a running attempt that coincides with one.
//!
//! Kernel messages are not readable directly (`dmesg_restrict`), and widening root access is not an
//! option, so the controller asks the journal, read-only, through an exact `journalctl` path that
//! the host configuration provides. An unreadable journal is *unknown*, never "no reset", and an
//! empty search result is only believed after the journal is independently shown to be readable.

use std::{
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::gpu_attempt_marker as marker;
pub use super::gpu_journal_probe::JournalGpuResetProbe;

/// What the kernel journal holds about GPU hangs/resets from some time on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResetScan {
    pub count: u32,
    /// The newest matching event's time, when the journal gave timestamps.
    pub latest_unix: Option<u64>,
    /// Distinct events behind the lines (reporting only; blocking counts every fresh line).
    pub event_groups: u32,
    /// SHA-256 of each matching journal line (microsecond timestamps make them unique), so an
    /// event that was already reviewed is recognised exactly and never lost to a time boundary.
    pub line_hashes: Vec<String>,
}

impl ResetScan {
    pub fn quiet() -> Self {
        Self::default()
    }

    /// A scan with `count` events and no per-line identity (tests only).
    #[cfg(test)]
    pub fn events(count: u32, latest_unix: Option<u64>) -> Self {
        Self {
            count,
            latest_unix,
            event_groups: count.min(1),
            line_hashes: Vec::new(),
        }
    }
}

/// GPU hang/reset events logged since `since_unix`, inclusive.
pub trait GpuResetProbe: Send {
    fn resets_since(&mut self, since_unix: u64) -> anyhow::Result<ResetScan>;
}

/// The original single-marker file name; still honoured as an incident record.
pub const LEGACY_BLOCKED_FILE: &str = "gpu-stability-blocked.json";
/// Every detected hang/reset is its own immutable, fsynced file with this prefix, so a later reset
/// can never be hidden by an earlier record or acknowledgement.
pub const INCIDENT_PREFIX: &str = "gpu-stability-incident-";
/// One line per reviewed incident, written by the human: `<incident file name without .json> <first
/// 16 hex of the incident file's sha256>`. It binds the acknowledgement to that exact record; a
/// timestamp, a different incident or an edited record never matches.
pub const ACK_FILE: &str = "gpu-stability-acks";
/// Consecutive unreadable journal checks during an attempt that are treated as an unknown, fatal
/// health state.
const MAX_UNKNOWN_POLLS: u32 = 3;
/// A running attempt is checked for a GPU reset at most this often.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// The window check runs every second; the journal is not queried that often.
const ADMISSION_CACHE: Duration = Duration::from_secs(10);

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The port-side state of the guard: one probe, the durable health state and the running attempt.
pub struct GpuGuard {
    probe: Box<dyn GpuResetProbe>,
    /// The private directory holding the incident records and the human acknowledgements.
    state_dir: PathBuf,
    pub(super) attempt_started_unix: Option<u64>,
    pub(super) last_poll: Option<Instant>,
    reset_seen: bool,
    /// An incident could not be written durably: blocked for the life of this process.
    latched: bool,
    unknown_polls: u32,
    pub(super) admission: Option<(Instant, bool)>,
    /// The separate configuration-qualification gate (GPU-03). Absent only where a caller has not asked
    /// for it; the production host always supplies one.
    qualification: Option<super::gpu_qualification::Gate>,
    /// The configuration fingerprint read when the current attempt began.
    attempt_config: Option<String>,
    /// The durable attempt-active marker id for the current attempt, once it is published.
    attempt_id: Option<String>,
}

struct Incident {
    stem: String,
    hash16: String,
    /// Upper bound of the events this record covers; `None` when the record is unreadable.
    covers_until: Option<u64>,
    /// SHA-256 of each journal line this record covers.
    lines: Vec<String>,
}

fn incident_name(name: &str) -> bool {
    name.ends_with(".json") && (name == LEGACY_BLOCKED_FILE || name.starts_with(INCIDENT_PREFIX))
}

/// Read a record the guard trusts: opened without following a symlink, a regular file owned by
/// this user that nobody else can write, and no larger than `limit`. Anything else is not read.
pub(super) fn read_trusted(path: &Path, limit: u64) -> Option<Vec<u8>> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || meta.uid() != crate::syscall::geteuid()
        || meta.mode() & 0o022 != 0
        || meta.len() > limit
    {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == meta.len()).then_some(bytes)
}

impl GpuGuard {
    pub fn new(probe: Box<dyn GpuResetProbe>, state_dir: PathBuf) -> Self {
        Self {
            probe,
            state_dir,
            attempt_started_unix: None,
            last_poll: None,
            reset_seen: false,
            latched: false,
            unknown_polls: 0,
            admission: None,
            qualification: None,
            attempt_config: None,
            attempt_id: None,
        }
    }

    /// Every incident on record; `None` when the directory cannot be listed (which blocks).
    fn incidents(&self) -> Option<Vec<Incident>> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.state_dir).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !incident_name(&name) {
                continue;
            }
            let bytes = read_trusted(&entry.path(), 64 * 1024);
            let covers_until = bytes.as_deref().and_then(|raw| {
                let value: serde_json::Value = serde_json::from_slice(raw).ok()?;
                let detected = value["detected_unix"].as_u64()?;
                Some(
                    value["last_event_unix"]
                        .as_u64()
                        .map_or(detected, |event| event.min(detected)),
                )
            });
            let lines = bytes
                .as_deref()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(raw).ok())
                .and_then(|value| {
                    value["line_sha256"].as_array().map(|items| {
                        items
                            .iter()
                            .filter_map(|item| item.as_str().map(str::to_owned))
                            .collect::<Vec<_>>()
                    })
                })
                .unwrap_or_default();
            found.push(Incident {
                stem: name.trim_end_matches(".json").to_string(),
                hash16: bytes
                    .as_deref()
                    .map(|raw| stutter_core::hash::sha256_hex(raw)[..16].to_string())
                    .unwrap_or_default(),
                covers_until,
                lines,
            });
        }
        Some(found)
    }

    /// The acknowledgement lines, only from a regular file owned by this user that nobody else can
    /// write. Anything else acknowledges nothing.
    fn acknowledgements(&self) -> Vec<(String, String)> {
        use std::os::unix::fs::MetadataExt;
        let path = self.state_dir.join(ACK_FILE);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            return Vec::new();
        };
        if !meta.is_file() || meta.mode() & 0o022 != 0 || meta.uid() != crate::syscall::geteuid() {
            return Vec::new();
        }
        let Some(bytes) = read_trusted(&path, 64 * 1024) else {
            return Vec::new();
        };
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let (id, hash) = (parts.next()?, parts.next()?);
                parts
                    .next()
                    .is_none()
                    .then(|| (id.to_string(), hash.to_string()))
            })
            .collect()
    }

    fn acknowledged(acks: &[(String, String)], incident: &Incident) -> bool {
        !incident.hash16.is_empty()
            && acks
                .iter()
                .any(|(id, hash)| *id == incident.stem && *hash == incident.hash16)
    }

    /// Whether any incident lacks its own acknowledgement (or the state cannot be read at all).
    pub fn blocked(&self) -> bool {
        if self.latched || self.marker_blocks() {
            return true;
        }
        let Some(incidents) = self.incidents() else {
            return true;
        };
        if incidents.is_empty() {
            return false;
        }
        let acks = self.acknowledgements();
        incidents
            .iter()
            .any(|incident| !Self::acknowledged(&acks, incident))
    }

    /// What acknowledged incidents already cover: events at or before the returned time, and the
    /// exact journal lines they recorded (so an event in the same second as a reviewed one is not
    /// lost, only the reviewed line itself is skipped). Unreadable records cover nothing, so their
    /// events are found (and blocked) again.
    fn reviewed(&self) -> (u64, std::collections::BTreeSet<String>) {
        let acks = self.acknowledgements();
        let incidents = self.incidents().unwrap_or_default();
        let reviewed: Vec<&Incident> = incidents
            .iter()
            .filter(|incident| Self::acknowledged(&acks, incident))
            .collect();
        let since = reviewed
            .iter()
            .filter_map(|incident| incident.covers_until)
            .max()
            .unwrap_or(0);
        let lines = reviewed
            .iter()
            .flat_map(|incident| incident.lines.iter().cloned())
            .collect();
        (since, lines)
    }

    /// Events in `scan` that no acknowledged incident covers.
    fn fresh_events(scan: &ResetScan, reviewed: &std::collections::BTreeSet<String>) -> u32 {
        let known: u32 = scan
            .line_hashes
            .iter()
            .filter(|hash| reviewed.contains(*hash))
            .count()
            .try_into()
            .unwrap_or(u32::MAX);
        scan.count.saturating_sub(known)
    }

    /// Persist a new incident (private, unique, fsynced with its directory). A failure latches the
    /// block for this process; it never silently drops the incident.
    fn record_block(&mut self, source: &str, scan: ResetScan) {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let detected = unix_now();
        let body = serde_json::json!({
            "version": 1,
            "detected_unix": detected,
            "last_event_unix": scan.latest_unix,
            "line_sha256": scan.line_hashes,
            "events": scan.count,
            "event_groups": scan.event_groups,
            "source": source,
            "acknowledge": "review the kernel journal, then append '<this file name without .json> <first 16 hex of sha256sum of this file>' to gpu-stability-acks (mode 0600)",
        })
        .to_string();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let mut outcome = Err(std::io::Error::other("no name"));
        for attempt in 0..8u32 {
            let name = format!(
                "{INCIDENT_PREFIX}{detected}-{nanos}-{}-{attempt}.json",
                std::process::id()
            );
            outcome = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(self.state_dir.join(name))
                .and_then(|mut file| {
                    file.write_all(body.as_bytes())?;
                    file.sync_all()
                });
            match &outcome {
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                _ => break,
            }
        }
        let outcome = outcome.and_then(|()| std::fs::File::open(&self.state_dir)?.sync_all());
        if let Err(error) = outcome {
            log::error!("the GPU stability incident could not be recorded: {error}");
            self.latched = true;
        }
    }

    /// Require a valid configuration-qualification receipt for admission (separate from the incident
    /// acknowledgement, which only reviews history).
    pub fn with_qualification(mut self, gate: super::gpu_qualification::Gate) -> Self {
        self.qualification = Some(gate);
        self
    }

    /// The qualification status now, or `None` when no gate is configured.
    pub fn qualification_status(&mut self) -> Option<super::gpu_qualification::Status> {
        self.qualification_for(None)
    }

    /// The qualification status for `envelope` (`None`: the configuration alone, which authorizes
    /// nothing). The kernel journal is replayed over the whole qualification window each time.
    fn qualification_for(
        &mut self,
        envelope: Option<&super::gpu_qualification::Envelope>,
    ) -> Option<super::gpu_qualification::Status> {
        let gate = self.qualification.as_ref()?;
        let probe = &mut self.probe;
        let mut replay = |from_unix: u64| {
            probe
                .resets_since(from_unix)
                .map(|scan| scan.count)
                .map_err(|_| ())
        };
        Some(gate.status(unix_now(), envelope, &mut replay))
    }

    /// Whether the GPU configuration differs from the one read when the attempt began. Only the stable
    /// identity is read (a few small files); the receipt and its evidence are not re-hashed on every poll.
    fn configuration_drifted(&self) -> bool {
        let Some(gate) = self.qualification.as_ref() else {
            return false;
        };
        match (&self.attempt_config, gate.current_identity()) {
            (Some(began), Ok(now)) => *began != now.fingerprint(),
            // An attempt that began without a readable identity has no baseline: it can never be shown unchanged.
            (None, _) => self.attempt_started_unix.is_some(),
            (Some(_), Err(_)) => true,
        }
    }

    fn qualified(&mut self, envelope: Option<&super::gpu_qualification::Envelope>) -> bool {
        self.qualification_for(envelope)
            .is_none_or(|status| status.is_qualified())
    }

    /// A launch request was just recorded: watch for resets from now on and publish the durable
    /// attempt-active marker. Returns `false` when the marker could not be made durable (or another
    /// unresolved attempt exists); the caller must then not launch.
    ///
    /// An earlier interrupted attempt that the owner reviewed (an acknowledgement line bound to exactly
    /// that marker) is retired first, its record preserved, but only when its settlement is verified (it
    /// belongs to an earlier boot). A reviewed attempt of this boot, an unreviewed one, or an unreadable
    /// marker blocks.
    pub fn begin_attempt(&mut self) -> bool {
        let now = unix_now();
        self.attempt_started_unix = Some(now);
        self.attempt_config = self
            .qualification
            .as_ref()
            .and_then(|gate| gate.current_identity().ok())
            .map(|identity| identity.fingerprint());
        self.reset_seen = false;
        self.unknown_polls = 0;
        self.last_poll = None;
        self.attempt_id = None;
        // With a production qualification gate, no identity means no baseline to hold the attempt to: refuse.
        if self.qualification.is_some() && self.attempt_config.is_none() {
            log::warn!("GPU configuration identity unreadable at launch; the attempt is refused");
            return false;
        }
        let Some(boot_id) = marker::current_boot_id() else {
            return false;
        };
        if !self.retire_reviewed_attempt(&boot_id) {
            return false;
        }
        let Some(attempt_id) = marker::new_attempt_id(now) else {
            return false;
        };
        let record = marker::Marker::new(
            attempt_id.clone(),
            boot_id,
            now,
            self.attempt_config.clone(),
        );
        if let Err(error) = marker::publish(&self.state_dir, &record) {
            log::warn!("the GPU attempt marker could not be published: {error}");
            return false;
        }
        self.attempt_id = Some(attempt_id);
        true
    }

    /// Retire the reviewed interrupted attempt, if any. `false` when a marker remains that must block.
    fn retire_reviewed_attempt(&self, running_boot: &str) -> bool {
        let marker::State::Active { hash16, .. } = marker::read_state(&self.state_dir) else {
            return matches!(marker::read_state(&self.state_dir), marker::State::Clear);
        };
        let reviewed = self
            .acknowledgements()
            .iter()
            .any(|(id, hash)| id == marker::ACK_STEM && *hash == hash16);
        if !reviewed {
            return false;
        }
        matches!(
            marker::retire_reviewed(&self.state_dir, &hash16, running_boot, false),
            Ok(marker::Retirement::Retired)
        )
    }

    /// The external launch is about to be requested: from here the outcome is unknown until sealed.
    pub fn mark_dispatched(&mut self) -> bool {
        self.attempt_id.as_deref().is_some_and(|id| {
            marker::set_phase(&self.state_dir, id, marker::Phase::Dispatched).is_ok()
        })
    }

    /// The attempt failed before anything external started: release the marker only with positive
    /// evidence (same boot, never dispatched). Otherwise it stays unresolved.
    pub fn cancel_attempt(&mut self) {
        if let (Some(id), Some(boot)) = (self.attempt_id.take(), marker::current_boot_id()) {
            let _ = marker::cancel_before_dispatch(&self.state_dir, &id, &boot);
        }
    }

    /// The launch was refused by the manager before it accepted anything (positive evidence the request was never made):
    /// release the marker even though it was marked dispatched. An ambiguous transmission must not call this.
    pub fn cancel_proven_undispatched(&mut self) {
        if let (Some(id), Some(boot)) = (self.attempt_id.take(), marker::current_boot_id()) {
            let _ = marker::cancel_proven_undispatched(&self.state_dir, &id, &boot);
        }
    }

    /// Settlement was proven: seal the marker only if the health check over the attempt is clean.
    /// A fault, an unknown journal or a latched error leaves it unsealed (unresolved), and says so.
    pub fn seal_attempt(&mut self) -> Seal {
        let (Some(id), Some(started)) = (self.attempt_id.clone(), self.attempt_started_unix) else {
            return Seal::NoAttempt;
        };
        if self.reset_seen || self.latched {
            return Seal::Unresolved;
        }
        match self.probe.resets_since(started.saturating_sub(2)) {
            Ok(scan) if scan.count == 0 && !self.configuration_drifted() => {
                if marker::seal(&self.state_dir, &id).is_ok() {
                    self.attempt_id = None;
                    Seal::Sealed
                } else {
                    Seal::Unresolved
                }
            }
            _ => Seal::Unresolved,
        }
    }

    /// An active marker withholds every launch until its owner review is on record and its settlement is
    /// verified (a boot change, a controller death or a host lockup never clears it on its own).
    fn marker_blocks(&self) -> bool {
        match marker::read_state(&self.state_dir) {
            marker::State::Clear => false,
            marker::State::Unreadable => true,
            // The marker of the attempt this guard is running is expected, not a finding.
            marker::State::Active { marker, .. }
                if self.attempt_id.as_deref() == Some(marker.attempt_id.as_str()) =>
            {
                false
            }
            // Reviewed alone is not settled: only a marker of an earlier boot is retirable.
            marker::State::Active { marker, hash16 } => {
                let reviewed = self
                    .acknowledgements()
                    .iter()
                    .any(|(id, hash)| id == marker::ACK_STEM && *hash == hash16);
                !reviewed || marker::current_boot_id().as_deref() == Some(marker.boot_id.as_str())
            }
        }
    }

    /// Admission (cached for a few seconds). No time cooldown: an unacknowledged incident, any GPU
    /// event after the reviewed ones (across every boot) or an unreadable journal withhold launch.
    pub fn quiet_for_admission(&mut self) -> bool {
        if self.blocked() {
            return false;
        }
        if let Some((at, quiet)) = self.admission
            && at.elapsed() < ADMISSION_CACHE
        {
            return quiet;
        }
        // Readiness only: the configuration may be qualified, but no workload is named, so this can never
        // authorize a launch. `admit_now` with the workload's envelope is the only admission.
        self.admit(None)
    }

    /// The decision for the workload `wanted`, without the cache: used at the last moment before a launch is
    /// sent. A qualification that does not cover this workload never admits it.
    pub fn admit_now(&mut self, wanted: &super::gpu_qualification::Envelope) -> bool {
        self.admit(Some(wanted))
    }

    fn admit(&mut self, envelope: Option<&super::gpu_qualification::Envelope>) -> bool {
        if self.blocked() {
            return false;
        }
        if !self.qualified(envelope) {
            self.admission = Some((Instant::now(), false));
            return false;
        }
        let (since, reviewed) = self.reviewed();
        let quiet = match self.probe.resets_since(since) {
            Ok(scan) if Self::fresh_events(&scan, &reviewed) == 0 => true,
            Ok(scan) => {
                self.record_block("admission", scan);
                false
            }
            Err(error) => {
                log::warn!(
                    "GPU health is unknown (journal unreadable); admission withheld: {error:#}"
                );
                false
            }
        };
        self.admission = Some((Instant::now(), quiet));
        quiet
    }

    /// During an attempt: a reset since the launch request, or repeated inability to check, is
    /// fatal and sticky. It also writes the durable incident.
    pub fn reset_during_attempt(&mut self) -> bool {
        if self.reset_seen || self.latched {
            return true;
        }
        let Some(started) = self.attempt_started_unix else {
            return false;
        };
        if self
            .last_poll
            .is_some_and(|at| at.elapsed() < POLL_INTERVAL)
        {
            return false;
        }
        self.last_poll = Some(Instant::now());
        // Material configuration drift during an attempt ends it like a fault would; no incident is
        // recorded (nothing was reset), and the next admission re-evaluates the qualification.
        if self.configuration_drifted() {
            log::warn!("the GPU configuration changed during an attempt");
            self.reset_seen = true;
            return true;
        }
        match self.probe.resets_since(started.saturating_sub(2)) {
            Ok(scan) if scan.count == 0 => self.unknown_polls = 0,
            Ok(scan) => {
                self.record_block("attempt", scan);
                self.reset_seen = true;
            }
            Err(error) => {
                self.unknown_polls += 1;
                log::warn!("GPU health check failed during an attempt: {error:#}");
                if self.unknown_polls >= MAX_UNKNOWN_POLLS {
                    self.record_block("unknown_during_attempt", ResetScan::quiet());
                    self.reset_seen = true;
                }
            }
        }
        self.reset_seen
    }
}

/// The outcome of sealing an attempt's marker after settlement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seal {
    /// The health check over the attempt was clean and the marker is sealed.
    Sealed,
    /// No attempt of this guard is active; nothing to seal.
    NoAttempt,
    /// The attempt's health could not be settled clean: the marker stays and the attempt is unresolved.
    Unresolved,
}

/// What a standalone health inspection found.
#[derive(Debug, serde::Serialize)]
pub struct HealthReport {
    /// `blocked` (an unacknowledged incident is on record), `unverified` (the journal could not be
    /// qualified, so nothing is proven either way) or `clear` (journal readable, nothing
    /// unacknowledged).
    pub state: &'static str,
    /// This inspection wrote a new incident record.
    pub recorded_now: bool,
    /// The reason the journal could not be qualified, when it could not.
    pub probe_error: Option<String>,
    pub incidents: Vec<IncidentView>,
    /// The qualification gate status code, or `not-configured`.
    pub qualification: &'static str,
    /// `clear`, `active` (an unsealed attempt marker is on record) or `unreadable`.
    pub attempt_marker: &'static str,
}

#[derive(Debug, serde::Serialize)]
pub struct IncidentView {
    pub file: String,
    pub acknowledged: bool,
    /// The exact line to append to `gpu-stability-acks` once the incident has been reviewed.
    pub acknowledgement_line: String,
}

impl GpuGuard {
    /// Query the journal and persist any unacknowledged GPU event as an incident, then report the
    /// resulting state. Changes nothing else: no campaign is armed and no game is touched.
    pub fn inspect(&mut self) -> HealthReport {
        let before = self.incidents().map_or(0, |found| found.len());
        let (since, reviewed) = self.reviewed();
        let mut probe_error = None;
        // While an incident already stands unacknowledged the journal would show the same events
        // again; it is reported, never duplicated.
        if !self.blocked() {
            match self.probe.resets_since(since) {
                Ok(scan) if Self::fresh_events(&scan, &reviewed) > 0 => {
                    self.record_block("inspection", scan);
                }
                Ok(_) => {}
                Err(error) => probe_error = Some(format!("{error:#}")),
            }
        }
        let acks = self.acknowledgements();
        let found = self.incidents().unwrap_or_default();
        let incidents = found
            .iter()
            .map(|incident| IncidentView {
                file: format!("{}.json", incident.stem),
                acknowledged: Self::acknowledged(&acks, incident),
                acknowledgement_line: format!("{} {}", incident.stem, incident.hash16),
            })
            .collect();
        let state = if self.blocked() {
            "blocked"
        } else if probe_error.is_some() {
            "unverified"
        } else {
            "clear"
        };
        HealthReport {
            state,
            recorded_now: found.len() > before,
            probe_error,
            incidents,
            qualification: self
                .qualification_status()
                .map_or("not-configured", |status| status.code()),
            attempt_marker: match marker::read_state(&self.state_dir) {
                marker::State::Clear => "clear",
                marker::State::Active { .. } => "active",
                marker::State::Unreadable => "unreadable",
            },
        }
    }
}

/// Whether an unacknowledged GPU incident (or an unreadable state directory) is on record in
/// `state_dir`. Read-only; used by verification, which has no journal probe of its own.
pub fn state_blocked(state_dir: &Path) -> bool {
    struct NoProbe;
    impl GpuResetProbe for NoProbe {
        fn resets_since(&mut self, _: u64) -> anyhow::Result<ResetScan> {
            anyhow::bail!("verification does not query the journal")
        }
    }
    GpuGuard::new(Box::new(NoProbe), state_dir.to_path_buf()).blocked()
}

#[cfg(test)]
#[path = "gpu_health_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "gpu_health_review_tests.rs"]
mod review_tests;
