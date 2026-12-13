//! The resident runtime's own observation of a research attempt: the shared observer the funnel arms on the attested
//! game process and the runtime feeds from the events it already handles (interval records, GPU samples). It counts
//! only what the runtime reports of that exact process, in the controller's canonical histogram layout, and keeps one
//! finished window per attempt for the sealed records the independent verifiers read. It never decides anything and
//! never reaches the controller: a second sensor path or a second optimizer is not created, the existing events are
//! read.

use std::sync::{Arc, Mutex};

use super::{
    action_child::ChildTarget,
    action_epochs::{Epoch, MAX_EPOCHS},
    child_verify::AttemptProcess,
    resident_membership::RowMembership,
};
use crate::{
    autotune::{objective::runnable_signal::is_primary_game_class, rolling_window::RollingWindow},
    metrics::{IntervalRecord, LatencyHistogram, LatencyHistogramBucket},
    recorder::{CpuFreqRecord, GpuSample},
};

/// Shared between the runtime (which reports its events) and the funnel (which opens and closes attempts).
pub type SharedResident = Arc<Mutex<ResidentObserver>>;
pub type OriginOf = guard_events::origin::SourceOrigin;

/// The guard facts of one window, read from the production objective-signal builder over the same events the
/// controller's own window holds: nothing here is a second definition of a frame tail or a throttle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuardFacts {
    pub frame_p99_ms: f64,
    pub frame_samples: u64,
    pub foreground_over_5ms: u64,
    pub thermal_degraded: bool,
    pub thermal_throttle_count: u64,
    pub cpu_power_limited: bool,
    pub gpu_power_limited: bool,
}

/// One attempt's finished window.
#[derive(Clone, Debug)]
pub struct AttemptResident {
    pub target: ChildTarget,
    /// The process's cgroup as the kernel showed it when the window opened (empty when unreadable).
    pub cgroup: String,
    pub attempt: Option<u32>,
    pub started_unix: u64,
    pub ended_unix: u64,
    /// The target game's merged runnable-delay population, in the canonical layout, and its maximum.
    pub histogram: Vec<LatencyHistogramBucket>,
    pub max_ns: u64,
    /// Events the sources dropped during the window.
    pub lost_events: u64,
    /// Interval records of the target that were not a valid canonical population (they are not counted).
    pub invalid_intervals: u64,
    /// A game process other than the target appeared in the target's intervals.
    pub target_changed: bool,
    /// The raw primary-class rows of the window by membership: the witness behind `target_changed`.
    pub membership: RowMembership,
    pub cpu_samples: u64,
    pub gpu_samples: u64,
    /// CPU frequency events the runtime saw while the attempt ran.
    pub cpu_freq_samples: u64,
    pub psi_samples: u64,
    /// The render devices the GPU samples named, and the samples that named none.
    pub gpu_devices: std::collections::BTreeSet<String>,
    pub gpu_unidentified: u64,
    /// The render devices the game process itself held open.
    pub renderer_nodes: std::collections::BTreeSet<String>,
    /// Looks at the host (one per interval the game was seen in) that showed each fact the crosswalk observes.
    pub host_samples: std::collections::BTreeMap<String, u64>,
    /// One epoch per interval event of the target, so the stretch while an action was held can be cut out exactly.
    pub epochs: Vec<Epoch>,
    /// The attempt outgrew the epoch bound: no pair is derived from this window.
    pub epochs_truncated: bool,
    /// The raw frame, GPU and CPU frequency events behind the guard facts, each with the second it was seen.
    pub guard_events: Vec<GuardEvent>,
    /// The attempt outgrew the event bound: no guard facts are cut from this window.
    pub guard_events_truncated: bool,
    /// Interval records of the window that carried no process identity: while any exists, the resource owners are not
    /// all identified (a scheduler interval alone does not say who owns the load).
    pub unattributed_intervals: u64,
    /// Planning passes that considered this process, and those that offered an authorized action: the planner's own
    /// account, from the decision stream the runtime already emits.
    pub evaluations: u64,
    /// Planning passes that ran but denied every authorized action (policy, capability, workload or manual-only),
    /// which is not evidence that no action was indicated.
    pub denied_evaluations: u64,
    pub affinity_candidates: u64,
    pub cgroup_candidates: u64,
    /// `None` when any of the signals the guards need was not observed over the window.
    pub guards: Option<GuardFacts>,
}

impl AttemptResident {
    /// Every GPU sample named one and the same device, and it is the one render device the game itself held open.
    pub fn gpu_identified(&self) -> bool {
        self.gpu_unidentified == 0
            && (self.gpu_samples == 0
                || (self.gpu_devices.len() == 1 && self.renderer_nodes == self.gpu_devices))
    }

    /// Events in the merged population.
    pub fn events(&self) -> u64 {
        self.histogram
            .iter()
            .fold(0u64, |total, bucket| total.saturating_add(bucket.count))
    }
}

#[derive(Debug)]
struct Running {
    target: ChildTarget,
    /// The controller's own rolling window type, fed the same events, so the guard facts are the production ones.
    window: RollingWindow,
    cgroup: String,
    attempt: Option<u32>,
    started_unix: u64,
    buckets: Vec<LatencyHistogramBucket>,
    max_ns: u64,
    lost: u64,
    invalid: u64,
    target_changed: bool,
    membership: RowMembership,
    cpu: u64,
    gpu: u64,
    cpu_freq: u64,
    psi: u64,
    gpu_devices: std::collections::BTreeSet<String>,
    gpu_unidentified: u64,
    renderer_nodes: std::collections::BTreeSet<String>,
    host: std::collections::BTreeMap<String, u64>,
    unattributed: u64,
    guard_events: Vec<GuardEvent>,
    guard_events_truncated: bool,
    /// How many batches of the running attempt's events have been written.
    live_batches: usize,
    epochs: Vec<Epoch>,
    epochs_truncated: bool,
    evaluations: u64,
    denied_evaluations: u64,
    affinity_candidates: u64,
    cgroup_candidates: u64,
}

#[derive(Debug, Default)]
pub struct ResidentObserver {
    running: Option<Running>,
    game_render_nodes: RenderNodes,
    finished: Vec<AttemptResident>,
    /// How many of the first ended windows have let their events and epochs go.
    released: usize,
    /// The clock that stamps an epoch (unix seconds); the system clock unless a test sets another.
    clock: Option<fn() -> u64>,
    /// Where the host's files are read from: `/` unless a test supplies a root.
    host_root: Option<std::path::PathBuf>,
    /// The workers of the campaign's own load, watched while an attempt is observed: pid and start time.
    watched_load: Vec<(u32, u64)>,
}

impl ResidentObserver {
    /// An attempt's game process is attested: start (or continue) observing it. A different process or attempt ends
    /// the previous window first.
    pub fn arm(&mut self, target: ChildTarget, attempt: Option<u32>, now_unix: u64) {
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.target == target && running.attempt == attempt)
        {
            return;
        }
        self.end_attempt(now_unix);
        #[cfg(test)]
        if let Some(clock) = TEST_CLOCK.with(std::cell::Cell::get) {
            (clock.arm)();
        }
        self.running = Some(Running {
            target,
            cgroup: cgroup::cgroup_of(target.pid.as_u32()),
            window: RollingWindow::new(std::time::Duration::from_secs(24 * 3_600)),
            attempt,
            started_unix: now_unix,
            buckets: LatencyHistogram::new().snapshot(),
            max_ns: 0,
            lost: 0,
            invalid: 0,
            target_changed: false,
            membership: RowMembership::default(),
            cpu: 0,
            gpu: 0,
            cpu_freq: 0,
            psi: 0,
            gpu_devices: std::collections::BTreeSet::new(),
            gpu_unidentified: 0,
            renderer_nodes: std::collections::BTreeSet::new(),
            host: std::collections::BTreeMap::new(),
            unattributed: 0,
            epochs: Vec::new(),
            epochs_truncated: false,
            guard_events: Vec::new(),
            guard_events_truncated: false,
            live_batches: 0,
            evaluations: 0,
            denied_evaluations: 0,
            affinity_candidates: 0,
            cgroup_candidates: 0,
        });
    }

    /// An interval event: the records it carried and the events its sources dropped since the last one.
    pub fn observe_intervals(&mut self, records: &[IntervalRecord], lost_events: u64) {
        let at = self.clock.map_or_else(unix_now, |clock| clock());
        self.observe_intervals_at(records, lost_events, at);
    }

    fn now(&self) -> u64 {
        self.clock.map_or_else(unix_now, |clock| clock())
    }

    /// A root for the host's files, where `/` is not the host the caller means.
    pub fn with_host_root(mut self, root: std::path::PathBuf) -> Self {
        self.host_root = Some(root);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_render_nodes(mut self, nodes: &[&str]) -> Self {
        self.game_render_nodes.fixed = Some(nodes.iter().map(|n| (*n).to_owned()).collect());
        self
    }

    /// A clock for the epochs (unix seconds), where the system's is not the one the caller means.
    pub fn with_clock(mut self, clock: fn() -> u64) -> Self {
        self.clock = Some(clock);
        self
    }

    /// As `observe_intervals`, for an event observed at `at_unix`.
    pub fn observe_intervals_at(
        &mut self,
        records: &[IntervalRecord],
        lost_events: u64,
        at_unix: u64,
    ) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        let mut epoch = Epoch {
            unix: at_unix,
            source_ms: 0,
            scheduler_timing: None,
            events: 0,
            max_ns: 0,
            counts: vec![0; running.buckets.len()],
        };
        running.lost = running.lost.saturating_add(lost_events);
        running.window.push_intervals(records.iter().cloned());
        running.keep(GuardEvent::interval(at_unix, records, lost_events));
        let unattributed = records.iter().filter(|r| r.process_pid.is_none()).count();
        running.unattributed = running.unattributed.saturating_add(unattributed as u64);
        let mut seen = false;
        let mut pressure_read = false;
        for record in records.iter().filter(|r| is_primary_game_class(r.class)) {
            match record.process_pid {
                Some(pid) if pid == running.target.pid.as_u32() => {
                    // The pid alone is not the process: a row of the same pid under another start time, or none, is an earlier
                    // or unauthenticated holder, never attributed to the target; the window is no longer known to be its.
                    if record.process_start_ticks != Some(running.target.start_ticks) {
                        running.membership.stale_start_rows += 1;
                        running.target_changed = true;
                        continue;
                    }
                    running.membership.target_rows += 1;
                }
                Some(_) => {
                    running.membership.other_pid_rows += 1;
                    running.target_changed = true;
                    continue;
                }
                None => {
                    running.membership.unattributed_rows += 1;
                    continue;
                }
            }
            seen = true;
            pressure_read |= record.psi_read;
            let canonical = LatencyHistogram::new().snapshot();
            let count = record
                .histogram
                .iter()
                .try_fold(0u64, |total, bucket| total.checked_add(bucket.count));
            let valid = record.histogram.len() == canonical.len()
                && record
                    .histogram
                    .iter()
                    .zip(&canonical)
                    .all(|(a, b)| a.upper_bound_ns == b.upper_bound_ns)
                && count == Some(record.samples);
            if !valid {
                running.invalid = running.invalid.saturating_add(1);
                continue;
            }
            for (bucket, incoming) in running.buckets.iter_mut().zip(&record.histogram) {
                bucket.count = bucket.count.saturating_add(incoming.count);
            }
            for (slot, incoming) in epoch.counts.iter_mut().zip(&record.histogram) {
                *slot = slot.saturating_add(incoming.count);
            }
            epoch.events = epoch.events.saturating_add(record.samples);
            epoch.max_ns = epoch.max_ns.max(record.max_ns);
            epoch.source_ms = epoch.source_ms.max(record.elapsed_ms);
            running.max_ns = running.max_ns.max(record.max_ns);
        }
        if epoch.events > 0 {
            epoch.scheduler_timing = crate::metrics::source_clock::SchedulerTiming::for_records(
                records.iter().filter(|record| {
                    is_primary_game_class(record.class)
                        && record.process_pid == Some(running.target.pid.as_u32())
                        && record.process_start_ticks == Some(running.target.start_ticks)
                }),
            );
            if running.epochs.len() < MAX_EPOCHS {
                running.epochs.push(epoch);
            } else {
                running.epochs_truncated = true;
            }
        }
        if seen {
            // One scheduler reading per interval in which the runtime saw the game, and one pressure reading only when
            // the kernel's pressure files were really read for it.
            running.cpu = running.cpu.saturating_add(1);
            running.psi = running.psi.saturating_add(u64::from(pressure_read));
            // The same PID under another start time is another process: the window is no longer the target's.
            if crate::telemetry::proc_view::live_process(
                std::path::Path::new("/proc"),
                running.target.pid.as_u32(),
            )
            .is_some_and(|live| live.start_ticks != running.target.start_ticks)
            {
                running.target_changed = true;
            }
            running.renderer_nodes.extend(
                self.game_render_nodes
                    .of(self.host_root.as_deref(), running.target.pid.as_u32()),
            );
            let root = self.host_root.as_deref();
            host_probe::tally(&mut running.host, root, &running.renderer_nodes);
        }
    }

    /// A planning decision the runtime just emitted about `target_root_pid`: one evaluation of the process, and which
    /// authorized actions it offered (eligible, or the one it selected).
    pub fn observe_decision(
        &mut self,
        target_root_pid: Option<u32>,
        planner: Option<&crate::autotune::planner::PlannerSummary>,
    ) {
        let Some(running) = self.running.as_mut() else {
            return;
        };
        if target_root_pid != Some(running.target.pid.as_u32()) {
            return;
        }
        // A decision without the planner's own summary is not an evaluation of the process, and neither is a pass the
        // planner skipped (observe mode, focus idle or unknown): none of them says whether an action was indicated.
        let Some(planner) = planner else {
            return;
        };
        let skipped = planner.no_action.as_ref().is_some_and(|none| {
            matches!(
                none.reason.as_str(),
                "observe mode does not suggest or apply" | "focus is idle or unknown"
            )
        });
        if skipped {
            return;
        }
        // A pass that offered nothing because every proposal was denied says the action was refused, not that it was
        // not indicated: it is kept apart and the abstention record refuses it.
        let denied = planner.selected.is_none()
            && planner.eligible_candidates.is_empty()
            && (!planner.grouped_denials.is_empty()
                || !planner.top_denied_candidates.is_empty()
                || !planner.missing_capabilities.is_empty()
                || !planner.workload_blocked.is_empty()
                || !planner.manual_only_suggestions.is_empty());
        if denied {
            running.denied_evaluations = running.denied_evaluations.saturating_add(1);
            return;
        }
        running.evaluations = running.evaluations.saturating_add(1);
        let offered = |kind: &str| {
            planner
                .eligible_candidates
                .iter()
                .any(|c| c.action_kind == kind)
                || planner
                    .selected
                    .as_ref()
                    .is_some_and(|s| s.action_kind == kind)
        };
        if offered("cpu_affinity_profile") {
            running.affinity_candidates = running.affinity_candidates.saturating_add(1);
        }
        if offered("cgroup_placement") {
            running.cgroup_candidates = running.cgroup_candidates.saturating_add(1);
        }
    }

    /// A GPU sample event while the attempt runs (counted only).
    pub fn observe_gpu_sample(&mut self) {
        if let Some(running) = self.running.as_mut() {
            running.gpu = running.gpu.saturating_add(1);
            running.gpu_unidentified = running.gpu_unidentified.saturating_add(1);
        }
    }

    /// A GPU sample event: counted, and held for the thermal and power guards.
    pub fn observe_gpu(&mut self, sample: &GpuSample) {
        self.keep_gpu(sample, self.now(), None);
    }

    /// A GPU sample whose collection was bracketed on the monitor clock (Audit 32 section 5), kept with that origin.
    pub fn observe_sourced_gpu(&mut self, sample: &GpuSample, origin: OriginOf) {
        self.keep_gpu(sample, self.now(), Some(origin));
    }

    /// As `observe_gpu`, for a sample seen at `at` (unix seconds) with the origin a test states.
    pub fn observe_gpu_at(&mut self, sample: &GpuSample, at: u64, origin: Option<OriginOf>) {
        self.keep_gpu(sample, at, origin);
    }
    fn keep_gpu(&mut self, sample: &GpuSample, at: u64, origin: Option<OriginOf>) {
        if let Some(running) = self.running.as_mut() {
            running.gpu = running.gpu.saturating_add(1);
            match sample.render_node.as_ref().or(sample.drm_card.as_ref()) {
                Some(device) => {
                    running.gpu_devices.insert(device.clone());
                }
                None => running.gpu_unidentified = running.gpu_unidentified.saturating_add(1),
            }
            running.window.push_gpu_sample(sample.clone());
            let sample = sample.clone();
            running.keep(GuardEvent::Gpu { at, origin, sample });
        }
    }

    /// A CPU frequency event while the attempt runs, held for the power guard.
    pub fn observe_cpu_freq(&mut self, event: &CpuFreqRecord) {
        let at = self.now();
        self.observe_cpu_freq_at(event, at);
    }

    /// As `observe_cpu_freq`, for an event seen at `at` (unix seconds).
    pub fn observe_cpu_freq_at(&mut self, event: &CpuFreqRecord, at: u64) {
        if let Some(running) = self.running.as_mut() {
            running.cpu_freq = running.cpu_freq.saturating_add(1);
            running.window.push_cpu_freq_event(event.clone());
            running.keep(GuardEvent::CpuFreq {
                at,
                event: event.clone(),
            });
        }
    }

    /// A block I/O of the target while the attempt runs, kept with the raw events.
    pub fn observe_block_io(&mut self, event: &crate::recorder::BlockIoRecord) {
        let at = self.now();
        if let Some(running) = self.running.as_mut() {
            running.keep(GuardEvent::BlockIo {
                at,
                event: event.clone(),
            });
        }
    }

    /// The attempt ended (or its process is gone): keep its window.
    pub fn end_attempt(&mut self, now_unix: u64) {
        if let Some(running) = self.running.take() {
            let guards = guard_events::facts_of(&running.window, running.target.pid.as_u32());
            self.finished.push(AttemptResident {
                target: running.target,
                cgroup: running.cgroup,
                attempt: running.attempt,
                started_unix: running.started_unix,
                // Timestamps are whole seconds: a window that opened and closed inside one second still spans that second.
                ended_unix: now_unix.max(running.started_unix.saturating_add(1)),
                histogram: running.buckets,
                max_ns: running.max_ns,
                lost_events: running.lost,
                invalid_intervals: running.invalid,
                target_changed: running.target_changed,
                membership: running.membership,
                cpu_samples: running.cpu,
                gpu_samples: running.gpu,
                cpu_freq_samples: running.cpu_freq,
                psi_samples: running.psi,
                gpu_devices: running.gpu_devices,
                gpu_unidentified: running.gpu_unidentified,
                renderer_nodes: running.renderer_nodes,
                host_samples: running.host,
                epochs: running.epochs,
                epochs_truncated: running.epochs_truncated,
                guard_events: running.guard_events,
                guard_events_truncated: running.guard_events_truncated,
                unattributed_intervals: running.unattributed,
                evaluations: running.evaluations,
                denied_evaluations: running.denied_evaluations,
                affinity_candidates: running.affinity_candidates,
                cgroup_candidates: running.cgroup_candidates,
                guards,
            });
        }
    }

    /// Close the current window and copy every finished one so they can be persisted without holding the observer;
    /// `acknowledge` is then given that batch's length.
    pub fn freeze(&mut self, now_unix: u64) -> Vec<AttemptResident> {
        self.end_attempt(now_unix);
        self.finished.clone()
    }

    /// The windows of the attempts that have ended and are not yet persisted.
    pub fn finished(&self) -> &[AttemptResident] {
        &self.finished
    }

    /// Drop exactly the first `count` windows, those a successful persistence covered.
    pub fn acknowledge(&mut self, count: usize) {
        let count = count.min(self.finished.len());
        self.finished.drain(..count);
        self.released = self.released.saturating_sub(count);
    }

    /// The process the open window is armed on.
    #[cfg(test)]
    /// When the running attempt's window began, for a test that feeds it readings.
    #[cfg(test)]
    pub(crate) fn started_unix(&self) -> Option<u64> {
        self.running.as_ref().map(|running| running.started_unix)
    }

    pub fn target(&self) -> Option<ChildTarget> {
        self.running.as_ref().map(|running| running.target)
    }

    pub fn is_observing(&self) -> bool {
        self.running.is_some()
    }
}

#[cfg(test)]
thread_local! {
    /// A clock a test installs for the epochs its observers stamp (the fixtures' sessions sit at synthetic unix times).
    pub(crate) static TEST_CLOCK: std::cell::Cell<Option<TestClock>> = const { std::cell::Cell::new(None) };
}

/// A test's clock for the epochs, and what it does when a new attempt is armed (a session starts its own time).
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct TestClock {
    pub now: fn() -> u64,
    pub arm: fn(),
}

fn unix_now() -> u64 {
    #[cfg(test)]
    if let Some(clock) = TEST_CLOCK.with(std::cell::Cell::get) {
        return (clock.now)();
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Where the game's open render devices are read from.
#[derive(Debug, Default)]
pub struct RenderNodes {
    /// A test's stand-in answer, where no process of the fixture's pid exists.
    #[cfg(test)]
    pub(crate) fixed: Option<std::collections::BTreeSet<String>>,
}

impl RenderNodes {
    fn of(&self, root: Option<&std::path::Path>, pid: u32) -> std::collections::BTreeSet<String> {
        // Fixture observers have synthetic pids: they hold the fixtures' one render node unless a test says otherwise.
        #[cfg(test)]
        if root.is_none() {
            return self
                .fixed
                .clone()
                .unwrap_or_else(|| ["renderD128".to_owned()].into());
        }
        host_probe::render_nodes(root.unwrap_or(std::path::Path::new("/")), pid)
    }
}

/// The file, beside a study, holding every attempt's raw observed window.
pub const WINDOWS_FILE: &str = "resident-windows.json";

/// One window as raw counters, the immutable evidence the sealed records are derived from.
pub fn window_record(window: &AttemptResident) -> serde_json::Value {
    let mut record = serde_json::json!({
        "attempt": window.attempt, "cgroup": window.cgroup,
        "pid": window.target.pid, "start_ticks": window.target.start_ticks, "uid": window.target.uid,
        "started_unix": window.started_unix, "ended_unix": window.ended_unix,
        "histogram": window.histogram, "max_ns": window.max_ns,
        "lost_events": window.lost_events, "invalid_intervals": window.invalid_intervals,
        "target_changed": window.target_changed,
        "membership": window.membership.record(),
        "epochs": window.epochs, "epochs_truncated": window.epochs_truncated,
        "cpu_samples": window.cpu_samples, "gpu_samples": window.gpu_samples, "cpu_freq_samples": window.cpu_freq_samples,
        "psi_samples": window.psi_samples, "gpu_devices": window.gpu_devices, "gpu_unidentified": window.gpu_unidentified, "renderer_nodes": window.renderer_nodes, "unattributed_intervals": window.unattributed_intervals, "evaluations": window.evaluations,
        "denied_evaluations": window.denied_evaluations,
        "affinity_candidates": window.affinity_candidates, "cgroup_candidates": window.cgroup_candidates,
        "guards": window.guards.map(|g| serde_json::json!({
            "frame_p99_ms": g.frame_p99_ms, "frame_samples": g.frame_samples,
            "foreground_over_5ms": g.foreground_over_5ms, "thermal_degraded": g.thermal_degraded,
            "thermal_throttle_count": g.thermal_throttle_count, "cpu_power_limited": g.cpu_power_limited,
            "gpu_power_limited": g.gpu_power_limited,
        })),
    });
    // What each look at the host showed, by counter name.
    for (name, count) in &window.host_samples {
        record[name] = (*count).into();
    }
    record
}

/// The resident-observation entry of one finished window, from what was counted (nothing is stated): the lost samples
/// are the dropped events and the unusable intervals, and a window that saw another game process is lossy too.
pub fn resident_entry(
    window: &AttemptResident,
    process: &AttemptProcess,
    cgroup: &str,
    renderer_bound: bool,
    owners_identified: bool,
    runnable_claim: bool,
) -> serde_json::Value {
    let mut collector =
        super::evidence_producers::ResidentCollector::new(process.clone(), window.started_unix);
    // The renderer is bound only if every GPU sample named one and the same render device.
    collector.renderer_bound(renderer_bound && window.gpu_identified());
    collector.cgroup(cgroup);
    collector.owners_identified(owners_identified);
    for _ in 0..window.cpu_samples {
        collector.cpu_sample();
    }
    for _ in 0..window.gpu_samples {
        collector.gpu_sample();
    }
    for _ in 0..window.psi_samples {
        collector.psi_sample();
    }
    let lost = window
        .lost_events
        .saturating_add(window.invalid_intervals)
        .saturating_add(u64::from(window.target_changed));
    collector.lost_samples(lost);
    collector.runnable(window.events(), lost);
    if runnable_claim {
        collector.claim_runnable();
    }
    collector.finish(window.ended_unix)
}

impl Running {
    /// Keep a guard event, or note that the bound is passed.
    fn keep(&mut self, event: GuardEvent) {
        if self.guard_events.len() >= guard_events::MAX_EVENTS {
            self.guard_events_truncated = true;
        } else {
            self.guard_events.push(event);
        }
    }
}

#[path = "resident_cgroup.rs"]
pub(crate) mod cgroup;
#[path = "resident_owner.rs"]
pub(crate) mod owner;

#[path = "host_probe.rs"]
pub(crate) mod host_probe;

#[path = "resident_archive.rs"]
pub(crate) mod archive;
#[path = "resident_frames.rs"]
mod frames;
#[path = "guard_events.rs"]
pub(crate) mod guard_events;
#[path = "resident_release.rs"]
pub(crate) mod release;
use guard_events::GuardEvent;

#[cfg(test)]
#[path = "resident_observer_tests.rs"]
pub(crate) mod tests;

#[cfg(test)]
#[path = "resident_stress_tests.rs"]
mod stress_tests;
