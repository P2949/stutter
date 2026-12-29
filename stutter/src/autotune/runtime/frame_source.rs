//! The opt-in bridge from `stutter game-run` capture directories to the runtime's frame window.
//!
//! Disabled unless `frame_capture_root` is configured, so source-less runnable-latency tuning is
//! unchanged. When enabled, the runtime looks for a verified launch whose process tree contains
//! the focused target, tails its MangoHud log through a confined session, feeds the frames into
//! the rolling window and lets `live_source::evaluate` decide trust every tick.
use std::{
    path::Path,
    time::{Duration, Instant},
};

use super::AutotuneRuntime;
use crate::{
    autotune::observation::WorkloadIdentity,
    telemetry::{
        identity::read_boot_id,
        launch_discovery::{DiscoveredLaunch, discover},
        managed_source::ManagedFrameSource,
        proc_view::live_process,
    },
};

/// How often a runtime without a source looks for one.
/// Both the game's frame rows and the monitor's interval times are whole milliseconds.
const FRAME_QUANTIZATION_NS: u64 = 1_000_000;
const DISCOVERY_INTERVAL: Duration = Duration::from_secs(5);
/// Most frames moved into the window by one poll.
const FRAMES_PER_POLL: usize = 2048;

/// Whether `launch` and the target belong to one launch tree.
pub(super) fn launch_matches_target(
    launch: &DiscoveredLaunch,
    target: &WorkloadIdentity,
    proc_root: &Path,
) -> bool {
    let Some(target_ticks) = target.process_starttime_ticks else {
        return false;
    };
    let record = &launch.record;
    if record.pid == target.root_pid && record.start_ticks == target_ticks {
        return true;
    }
    if launch
        .live
        .ancestors
        .iter()
        .any(|&(pid, ticks)| pid == target.root_pid && ticks == target_ticks)
    {
        return true;
    }
    live_process(proc_root, target.root_pid).is_some_and(|live| {
        live.start_ticks == target_ticks
            && live
                .ancestors
                .iter()
                .any(|&(pid, ticks)| pid == record.pid && ticks == record.start_ticks)
    })
}

impl AutotuneRuntime {
    /// The root frames are discovered under: a running campaign's declared study capture root, else the configured one.
    fn frame_root(&self) -> Option<std::path::PathBuf> {
        self.research_capture_root.clone().or_else(|| {
            self.config
                .daemon_config
                .autotune
                .frame_capture_root
                .clone()
        })
    }

    /// Finds, polls and retires the managed frame source. A no-op without a root.
    pub(super) fn poll_frame_source(&mut self, identity: Option<&WorkloadIdentity>) {
        let Some(root) = self.frame_root() else {
            return;
        };
        let proc_root = Path::new("/proc");
        let now = Instant::now();
        if self.managed_source.is_none() {
            self.discover_frame_source(&root, proc_root, now, identity);
        }
        let Some(source) = self.managed_source.as_mut() else {
            return;
        };
        let outcome = source.poll(proc_root, now, FRAMES_PER_POLL);
        if outcome.gone {
            seal_withheld_frames(
                std::mem::take(&mut self.frame_withheld),
                self.research_resident.as_ref(),
                self.managed_source.as_ref(),
            );
            self.managed_source = None;
            self.frame_source = None;
            self.frame_withheld = 0;
            self.frame_clock = crate::telemetry::frame_clock::FrameClock::default();
            self.controller.window.clear_frames();
            return;
        }
        // The game's clock is not the monitor's: every frame is mapped through a measured offset,
        // and the source's alignment uncertainty is whatever that measurement can bound (unknown
        // until it can bound it), never an assumed zero.
        // With a monitor clock anchor, "now" on that clock is read from CLOCK_MONOTONIC against the anchor's own origin bracket
        // (Audit 34 section 4), never from when the newest interval arrived; the bracket's width is part of the uncertainty. An
        // anchor that cannot be read now (another boot, a suspend) places nothing. Without one, the reception estimate only
        // serves the controller: no research origin is stated for it.
        let (monitor_now, bracket_ms) = match self.monitor_anchor.as_ref() {
            Some(anchor) => match anchor.elapsed_now() {
                Some((elapsed_ms, width_ns)) => (Some(elapsed_ms), width_ns as f64 / 1_000_000.0),
                None => (None, f64::INFINITY),
            },
            None => (
                self.interval_anchor.map(|(elapsed_ms, arrived)| {
                    elapsed_ms.saturating_add(
                        u64::try_from(now.saturating_duration_since(arrived).as_millis())
                            .unwrap_or(u64::MAX),
                    )
                }),
                0.0,
            ),
        };
        let aligned = self
            .frame_clock
            .align(now, monitor_now, FRAMES_PER_POLL, outcome.frames);
        let uncertainty = self.frame_clock.uncertainty_ms() + bracket_ms;
        if aligned.epoch_changed {
            // A new epoch (rotation, truncation, replacement) never mixes with the old frames,
            // and what was lost in the old one does not taint the new one. This poll's own losses are the new one's.
            source.begin_epoch_loss_window();
            seal_withheld_frames(
                std::mem::take(&mut self.frame_withheld),
                self.research_resident.as_ref(),
                Some(&*source),
            );
        }
        source.record_alignment(uncertainty, aligned.unplaced);
        if aligned.epoch_changed || aligned.invalidate_window {
            // Frames mapped under an earlier alignment are not covered by this one. Clearing also
            // withdraws the attestation, which is re-derived from the source on this tick.
            self.controller.window.clear_frames();
        }
        if aligned.epoch_changed || aligned.invalidate_window {
            self.frame_generation = self.frame_generation.wrapping_add(1);
        }
        // What the research record may say of these frames: their placement is a measured mapping onto the monitor clock the
        // monitor itself bracketed, bounded by the alignment plus the millisecond quantization of both clocks. Frames whose
        // mapping is not bounded (or with no stated monitor clock) are not part of the research record at all.
        let origin = frame_origin(
            self.monitor_anchor.as_ref(),
            uncertainty,
            self.frame_generation,
            aligned.unplaced,
        );
        let resident = origin.as_ref().and(self.research_resident.clone());
        // Whose frames these are: only frames of the attempt's own process enter its record or its receipt.
        let snapshot = source.shared_status().lock().ok().map(|status| {
            crate::autotune::research::telemetry_observer::SourceSnapshot::of(&status, now)
        });
        let producer = snapshot
            .as_ref()
            .and_then(|s| Some((s.producer_pid?, s.producer_start_ticks?)));
        let current = aligned.frames.last().map(|(epoch, _)| *epoch);
        if origin.is_none() {
            // Frames read before their placement is bounded are missing from the record; the first placed frame says so.
            let held = aligned
                .frames
                .iter()
                .filter(|(epoch, _)| Some(*epoch) == current)
                .count();
            self.frame_withheld = self
                .frame_withheld
                .saturating_add(u64::try_from(held).unwrap_or(u64::MAX))
                .saturating_add(aligned.unplaced);
        }
        let now_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let unplaced_owed = aligned.unplaced;
        if let (Some(Ok(mut observer)), Some(snapshot)) = (
            self.research_telemetry.as_ref().map(|t| t.lock()),
            snapshot.as_ref(),
        ) {
            let frames = u64::try_from(aligned.frames.len()).unwrap_or(u64::MAX);
            let old_epoch = aligned
                .frames
                .iter()
                .filter(|(epoch, _)| Some(*epoch) != current)
                .count();
            observer.count_delivery(
                snapshot,
                crate::autotune::research::telemetry_observer::Delivery {
                    delivered: frames.saturating_add(aligned.unplaced),
                    old_epoch: u64::try_from(old_epoch).unwrap_or(u64::MAX),
                    unplaced: aligned.unplaced,
                    replayed: source.take_replayed(),
                },
            );
        }
        let mut newest_mapped = None;
        let mut first = true;
        for (epoch, event) in aligned.frames {
            if Some(epoch) != current {
                continue;
            }
            self.frame_epoch = epoch;
            newest_mapped = Some(event.elapsed_ms);
            if let Some(origin) = &origin {
                let mut origin = origin.clone();
                origin.epoch = epoch;
                // The rows the source could not place, and those withheld before placement was bounded, are lost before
                // the first frame of this poll, not every frame.
                if std::mem::take(&mut first) {
                    origin.lost_before = origin
                        .lost_before
                        .saturating_add(std::mem::take(&mut self.frame_withheld));
                } else {
                    origin.lost_before = 0;
                }
                if let (Some(Ok(mut observer)), Some(producer)) =
                    (resident.as_ref().map(|resident| resident.lock()), producer)
                {
                    observer.observe_sourced_frame(&event, origin, producer);
                }
                if let (Some(Ok(mut observer)), Some(snapshot)) = (
                    self.research_telemetry.as_ref().map(|t| t.lock()),
                    snapshot.as_ref(),
                ) {
                    let age_ms = monitor_now.map_or(0, |now| now.saturating_sub(event.elapsed_ms));
                    // Rounded up, so the projected second is never later than the frame's true second: an error can only drop a
                    // boundary frame, never admit one from outside the measured window.
                    observer.count_sourced_frame_at(
                        now_unix.saturating_sub(age_ms.div_ceil(1000)),
                        snapshot,
                    );
                }
            }
            self.controller.window.push_frame(event);
        }
        // A poll that placed rows but delivered no frame to carry them (only unplaced rows) still owes that loss: it is held
        // for the next frame or sealed at the next boundary, never dropped with the poll.
        if first && origin.is_some() {
            self.frame_withheld = self.frame_withheld.saturating_add(unplaced_owed);
        }
        // Frame age is measured on the controller's clock from the frame's mapped time, never
        // from when it was read: an old backlog read now is old. It is only claimed when the
        // alignment itself is bounded, and an unknown age stays unknown (it ages, never refreshes).
        if let (Some(mapped), Some(now_ms), true) =
            (newest_mapped, monitor_now, uncertainty.is_finite())
        {
            let age_ms = now_ms.saturating_sub(mapped);
            source.record_frame_age(now, Some(Duration::from_millis(age_ms)));
        }
    }

    fn discover_frame_source(
        &mut self,
        root: &Path,
        proc_root: &Path,
        now: Instant,
        identity: Option<&WorkloadIdentity>,
    ) {
        if self
            .last_frame_discovery
            .is_some_and(|at| now.duration_since(at) < DISCOVERY_INTERVAL)
        {
            return;
        }
        self.last_frame_discovery = Some(now);
        let Some(identity) = identity.cloned() else {
            return;
        };
        let Ok(boot_id) = read_boot_id() else {
            return;
        };
        let uid = crate::syscall::geteuid();
        let launches = match discover(root, uid, &boot_id, proc_root) {
            Ok(launches) => launches,
            Err(error) => {
                log::warn!(
                    "frame_capture_root_refused path={} err={error:?}",
                    root.display()
                );
                return;
            }
        };
        let Some(launch) = launches
            .into_iter()
            .find(|launch| launch_matches_target(launch, &identity, proc_root))
        else {
            return;
        };
        let source = ManagedFrameSource::new(launch, uid);
        // Another source: frames of the earlier one never pass as the same generation.
        self.frame_generation = self.frame_generation.wrapping_add(1);
        self.frame_source = Some(source.shared_status());
        self.frame_epoch = 0;
        self.frame_withheld = 0;
        self.frame_clock = crate::telemetry::frame_clock::FrameClock::default();
        self.managed_source = Some(source);
    }
}

impl AutotuneRuntime {
    /// The clock the interval times are on, as the monitor itself bracketed it in its newest valid record; a change of clock is a
    /// new frame generation.
    pub(super) fn adopt_monitor_clock(&mut self, records: &[crate::metrics::IntervalRecord]) {
        // The newest interval's time on the monitor clock is the controller's "now", the reference the game's frame clock is
        // mapped onto.
        if let Some(latest) = records.iter().map(|record| record.elapsed_ms).max() {
            self.interval_anchor = Some((latest, std::time::Instant::now()));
        }
        let anchor = records
            .iter()
            .rev()
            .find_map(|record| record.scheduler_timing.as_ref())
            .filter(|timing| timing.valid())
            .map(|timing| timing.anchor.clone());
        if anchor.is_some() && anchor != self.monitor_anchor {
            self.frame_generation = self.frame_generation.wrapping_add(1);
            self.clock_generation = self.clock_generation.wrapping_add(1);
            self.monitor_anchor = anchor;
        }
    }

    /// Ends a measurement phase: clears the window and discards the frames already waiting in the
    /// source, so nothing produced before the boundary is scored in the next phase.
    pub(super) fn clear_measurement_window(&mut self) {
        // What this phase owes is sealed into its own attempt before the boundary, not zeroed with the window: it must
        // not vanish, and it must not be charged to the next attempt.
        seal_withheld_frames(
            std::mem::take(&mut self.frame_withheld),
            self.research_resident.as_ref(),
            self.managed_source.as_ref(),
        );
        self.controller.window.clear();
        if let Some(source) = self.managed_source.as_mut() {
            source.discard_pending(Path::new("/proc"), Instant::now());
        }
    }
}

impl AutotuneRuntime {
    /// Whether frame capture is configured at all; without it nothing here runs.
    pub(super) fn frame_capture_enabled(&self) -> bool {
        self.frame_root().is_some()
    }

    /// Retires a source that does not belong to the target *as it is now*. A focus change, a
    /// replaced process or a lost identity ends the source and its attestation at once, before any
    /// frame from it can be read for, or attested against, the new target.
    pub(super) fn reconcile_frame_source(&mut self, identity: Option<&WorkloadIdentity>) {
        let Some(source) = self.managed_source.as_ref() else {
            return;
        };
        let belongs = identity.is_some_and(|identity| {
            launch_matches_target(source.launch(), identity, Path::new("/proc"))
        });
        if belongs {
            return;
        }
        self.retire_frame_source();
    }

    /// Ends the current source and its attestation (a later source is a new generation when discovered).
    pub(super) fn retire_frame_source(&mut self) {
        // Rows withheld or unplaced before this retirement have no later frame to be counted on: they are sealed into the attempt's
        // record now, never dropped with the counter or reset by the next discovery.
        seal_withheld_frames(
            std::mem::take(&mut self.frame_withheld),
            self.research_resident.as_ref(),
            self.managed_source.as_ref(),
        );
        self.managed_source = None;
        self.frame_source = None;
        self.frame_clock = crate::telemetry::frame_clock::FrameClock::default();
        self.frame_epoch = 0;
        self.controller.window.clear_frames();
    }
}

/// The origin a managed source's frames carry into the research record, or `None` when their placement is not measured: no
/// monitor clock stated, or an alignment that is not bounded. The bound is the alignment's own plus the millisecond
/// quantization of both clocks; the epoch is filled in per frame.
pub(super) fn frame_origin(
    anchor: Option<&crate::metrics::source_clock::MonitorClockAnchor>,
    uncertainty_ms: f64,
    generation: u64,
    unplaced: u64,
) -> Option<crate::autotune::research::resident_observer::guard_events::origin::SourceOrigin> {
    use crate::autotune::research::resident_observer::guard_events::origin::{
        OriginClock, SourceOrigin, stated_bound,
    };
    let anchor = anchor?;
    if !uncertainty_ms.is_finite() || uncertainty_ms < 0.0 {
        return None;
    }
    Some(SourceOrigin {
        boot_id: anchor.boot_id.clone(),
        clock: OriginClock::Monotonic,
        epoch: 0,
        generation,
        uncertainty_ns: stated_bound(
            ((uncertainty_ms * 1_000_000.0).ceil() as u64).saturating_add(FRAME_QUANTIZATION_NS),
            true,
        ),
        acquired: true,
        anchor_key: Some(anchor.key()),
        lost_before: unplaced,
    })
}

/// The origin a GPU sample carries into the research record, or `None` when its collection was not measured on the stated monitor
/// clock: no monitor clock, no acquisition range, or a range off that boot or continuous clock. The bound covers the whole read,
/// the monitor origin's own bracket and the stamp's truncation, stated by its class.
pub(super) fn gpu_origin(
    anchor: Option<&crate::metrics::source_clock::MonitorClockAnchor>,
    acquisition: Option<&crate::metrics::source_clock::AcquisitionRange>,
    elapsed_ms: u64,
    generation: u64,
) -> Option<crate::autotune::research::resident_observer::guard_events::origin::SourceOrigin> {
    use crate::autotune::research::resident_observer::guard_events::origin::{
        OriginClock, SourceOrigin, stated_bound,
    };
    let anchor = anchor?;
    let measured = acquisition?.placement_bound_ns(anchor, elapsed_ms)?;
    Some(SourceOrigin {
        boot_id: anchor.boot_id.clone(),
        clock: OriginClock::Monotonic,
        epoch: 0,
        generation,
        uncertainty_ns: stated_bound(measured, false),
        acquired: true,
        anchor_key: Some(anchor.key()),
        lost_before: 0,
    })
}

/// What was withheld or unplaced and has no later frame to be counted on is sealed into the attempt's record as a loss, never
/// dropped with the counter.
fn seal_withheld_frames(
    lost: u64,
    resident: Option<&crate::autotune::research::resident_observer::SharedResident>,
    source: Option<&ManagedFrameSource>,
) {
    let producer = source.and_then(|source| {
        let status = source.shared_status();
        let status = status.lock().ok()?;
        let snapshot = crate::autotune::research::telemetry_observer::SourceSnapshot::of(
            &status,
            Instant::now(),
        );
        Some((snapshot.producer_pid?, snapshot.producer_start_ticks?))
    });
    if let (Some(resident), Some(producer)) = (resident, producer)
        && let Ok(mut observer) = resident.lock()
    {
        observer.seal_frame_loss(lost, producer);
    }
}
