//! The producer half of the sealed records the independent verifiers read: collectors the resident runtime feeds
//! during an attempt and that turn what it counted into exactly the documents `resident_observation` and
//! `action_latency` verify. Nothing here measures anything: a collector holds only what it was given, derives the
//! histogram and the counts from raw samples (never a stated percentile or a declared quality), and the output is
//! checked by the same verifiers a campaign is, so producer and verifier cannot drift apart. The collectors are fed from
//! the runtime's own event path: `AutotuneRuntime::on_event` drives the resident observer (`resident_observer`), which
//! builds the `ResidentCollector`, and `driver_attempts_resident` seals the latency pairs through
//! `LatencyWindowBuilder`. Only the samples themselves need the live game.

use serde_json::{Value, json};

use super::child_verify::AttemptProcess;

/// What one attempt's resident observation is built from.
#[derive(Clone, Debug)]
pub struct ResidentCollector {
    process: AttemptProcess,
    window_start: u64,
    renderer_bound: bool,
    cgroup: String,
    cpu: u64,
    gpu: u64,
    psi: u64,
    lost: u64,
    owners_identified: bool,
    runnable_events: u64,
    runnable_lost: u64,
    runnable_claim: bool,
}

impl ResidentCollector {
    /// Start observing the attested game process of one attempt at `now_unix`.
    pub fn new(process: AttemptProcess, now_unix: u64) -> Self {
        Self {
            process,
            window_start: now_unix,
            renderer_bound: false,
            cgroup: String::new(),
            cpu: 0,
            gpu: 0,
            psi: 0,
            lost: 0,
            owners_identified: false,
            runnable_events: 0,
            runnable_lost: 0,
            runnable_claim: false,
        }
    }
    pub fn renderer_bound(&mut self, bound: bool) {
        self.renderer_bound = bound;
    }
    pub fn cgroup(&mut self, path: &str) {
        self.cgroup = path.to_owned();
    }
    pub fn cpu_sample(&mut self) {
        self.cpu += 1;
    }
    pub fn gpu_sample(&mut self) {
        self.gpu += 1;
    }
    pub fn psi_sample(&mut self) {
        self.psi += 1;
    }
    pub fn lost_samples(&mut self, count: u64) {
        self.lost += count;
    }
    pub fn owners_identified(&mut self, identified: bool) {
        self.owners_identified = identified;
    }
    pub fn runnable(&mut self, events: u64, lost: u64) {
        self.runnable_events += events;
        self.runnable_lost += lost;
    }
    /// This attempt will be used to claim a runnable-latency measurement.
    pub fn claim_runnable(&mut self) {
        self.runnable_claim = true;
    }
    /// The attempt ended at `end_unix`: the entry for the record.
    pub fn finish(&self, end_unix: u64) -> Value {
        json!({
            "slot": self.process.slot, "pid": self.process.pid, "start_ticks": self.process.start_ticks,
            "uid": self.process.uid, "window_start_unix": self.window_start, "window_end_unix": end_unix,
            "renderer_bound": self.renderer_bound, "cgroup": self.cgroup,
            "cpu_samples": self.cpu, "gpu_samples": self.gpu, "psi_samples": self.psi,
            "lost_samples": self.lost, "owners_identified": self.owners_identified,
            "runnable_events": self.runnable_events, "runnable_lost": self.runnable_lost,
            "runnable_claim": self.runnable_claim,
        })
    }
}

/// The document `resident_observation` verifies, from every attempt's finished entry.
pub fn resident_observation_document(entries: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({ "schema": 2, "attempts": entries })).unwrap_or_default()
}

/// What the foreground and the host reported over a window, for the production guardrails.
#[derive(Clone, Copy, Debug)]
pub struct WindowGuards {
    pub foreground_p99_ms: f64,
    pub foreground_samples: u64,
    pub foreground_over_5ms: u64,
    pub thermal_degraded: bool,
    pub thermal_throttle_count: u64,
    pub cpu_power_limited: bool,
    pub gpu_power_limited: bool,
}

/// One attempt's runnable-delay population, counted event by event into the controller's own canonical histogram
/// (the same buckets, so a quantization the controller has, the replay has, and no other).
#[derive(Clone, Debug)]
pub struct LatencyWindowBuilder {
    start_unix: u64,
    buckets: Vec<crate::metrics::LatencyHistogramBucket>,
    max_ns: u64,
    lost: u64,
    same_target: bool,
}

impl LatencyWindowBuilder {
    pub fn new(now_unix: u64) -> Self {
        Self {
            start_unix: now_unix,
            buckets: crate::metrics::LatencyHistogram::new().snapshot(),
            max_ns: 0,
            lost: 0,
            same_target: true,
        }
    }
    /// One runnable-delay event of the scoped game target, in nanoseconds as the kernel source reports it. A delay
    /// that is not a number of nanoseconds cannot be passed: the type is the validation.
    pub fn event(&mut self, delay_ns: u64) {
        // The controller's own rule: the first bucket whose bound holds the delay, else the unbounded last one.
        let index = self
            .buckets
            .iter()
            .position(|bucket| bucket.upper_bound_ns.is_some_and(|bound| delay_ns <= bound))
            .unwrap_or(self.buckets.len() - 1);
        self.buckets[index].count = self.buckets[index].count.saturating_add(1);
        self.max_ns = self.max_ns.max(delay_ns);
    }

    /// A population the resident runtime already merged in the controller's canonical layout (its interval records'
    /// histograms summed). A layout that is not the canonical one is refused, never reinterpreted.
    pub fn from_population(
        now_unix: u64,
        buckets: Vec<crate::metrics::LatencyHistogramBucket>,
        max_ns: u64,
    ) -> Option<Self> {
        let canonical = crate::metrics::LatencyHistogram::new().snapshot();
        let same_layout = buckets.len() == canonical.len()
            && buckets
                .iter()
                .zip(&canonical)
                .all(|(a, b)| a.upper_bound_ns == b.upper_bound_ns);
        same_layout.then_some(Self {
            start_unix: now_unix,
            buckets,
            max_ns,
            lost: 0,
            same_target: true,
        })
    }
    /// Events the source dropped, or samples that could not be read: the window is then not a population.
    pub fn lost(&mut self, count: u64) {
        self.lost = self.lost.saturating_add(count);
    }
    /// The scoped target changed during the window (a different process): the window is not one population.
    pub fn target_changed(&mut self) {
        self.same_target = false;
    }
    /// The window ended at `end_unix`, with the guard facts the host observed over the same time.
    pub fn finish(&self, end_unix: u64, guards: WindowGuards) -> Value {
        json!({
            "start_unix": self.start_unix, "end_unix": end_unix, "lost": self.lost,
            "same_target": self.same_target, "histogram": self.buckets,
            "max_ns": self.max_ns,
            "foreground_p99_ms": guards.foreground_p99_ms,
            "foreground_samples": guards.foreground_samples,
            "foreground_over_5ms": guards.foreground_over_5ms,
            "thermal_degraded": guards.thermal_degraded,
            "thermal_throttle_count": guards.thermal_throttle_count,
            "cpu_power_limited": guards.cpu_power_limited,
            "gpu_power_limited": guards.gpu_power_limited,
        })
    }
}

/// One planned pair of an action study: the Off and On attempts with the very processes they recorded.
pub fn latency_pair(off: (&AttemptProcess, Value), on: (&AttemptProcess, Value)) -> Value {
    let identity =
        |p: &AttemptProcess| json!({ "pid": p.pid, "start_ticks": p.start_ticks, "uid": p.uid });
    json!({
        "off_slot": off.0.slot, "on_slot": on.0.slot,
        "off_process": identity(off.0), "on_process": identity(on.0),
        "off": off.1, "on": on.1,
    })
}

/// The document `action_latency` verifies.
pub fn action_latency_document(pairs: Vec<Value>) -> Vec<u8> {
    serde_json::to_vec(&json!({ "schema": 3, "metric": "GameRunnableLatency", "pairs": pairs }))
        .unwrap_or_default()
}

/// The boot the fixtures' worker records name: the fixture intent's own.
const FIXTURE_BOOT: &str = "boot-1";

/// A run of the privileged worker's transaction export, in the format its research export writes: one append-only,
/// hash-chained record per lifecycle event (`prepared`, `applied`, `restored`, ...), naming the exact transaction and the
/// process the plan was frozen on. Records are chained from the first one pushed, as the worker chains its own file.
pub struct WorkerExport {
    records: Vec<Value>,
    seq: u64,
    prev: String,
}

impl Default for WorkerExport {
    fn default() -> Self {
        Self {
            records: Vec::new(),
            seq: 0,
            prev: crate::daemon::privilege::research_export::GENESIS.to_owned(),
        }
    }
}

impl WorkerExport {
    /// One lifecycle `event` of `transaction` for `action_id` on `process` (pid, start ticks) at `at_unix`.
    pub fn push(
        &mut self,
        event: &str,
        transaction: &str,
        action_id: &str,
        process: (u32, u64),
        at_unix: u64,
    ) {
        let mut body = json!({
            "seq": self.seq + 1, "prev": self.prev,
            "unix_nanos": (u128::from(at_unix) * 1_000_000_000).to_string(),
            "boot_id": FIXTURE_BOOT, "event": event, "transaction": transaction, "action_id": action_id,
            "operation": "CpuAffinityProfile",
            "process": { "pid": process.0, "start_ticks": process.1 },
            "success": true, "dropped_before": 0,
        });
        let hash = crate::daemon::privilege::research_export::record_hash(&body);
        body["hash"] = json!(hash);
        self.seq += 1;
        self.prev = hash;
        self.records.push(body);
    }

    /// One whole transaction: issued at `prepared`, applied at `applied` and restored at `restored`.
    pub fn transaction(
        &mut self,
        transaction: &str,
        action_id: &str,
        process: (u32, u64),
        (prepared, applied, restored): (u64, u64, u64),
    ) {
        self.push("prepared", transaction, action_id, process, prepared);
        self.push("applied", transaction, action_id, process, applied);
        self.push("restored", transaction, action_id, process, restored);
    }

    pub fn records(&self) -> &[Value] {
        &self.records
    }
}

/// Put a worker's export beside a study as the resident copies one: the records from the chain's start, and the cursors
/// the copy begins and ends at.
pub fn write_worker_export(study: &std::path::Path, records: &[Value]) {
    use std::os::unix::fs::PermissionsExt;

    use super::evidence_archive::cursor::{END_FILE, ExportCursor, START_FILE};
    let end = records
        .last()
        .map_or_else(ExportCursor::genesis, |last| ExportCursor {
            seq: last["seq"].as_u64().unwrap_or(0),
            hash: last["hash"].as_str().unwrap_or_default().to_owned(),
        });
    for (name, bytes) in [
        (super::worker_provenance::FILE, serde_json::to_vec(records)),
        (START_FILE, serde_json::to_vec(&ExportCursor::genesis())),
        (END_FILE, serde_json::to_vec(&end)),
    ] {
        let file = study.join(name);
        let private = std::fs::Permissions::from_mode(0o600);
        let _ = std::fs::set_permissions(&file, private.clone());
        let written = bytes.map(|bytes| std::fs::write(&file, bytes));
        assert!(written.is_ok_and(|written| written.is_ok()), "{name}");
        let _ = std::fs::set_permissions(&file, private);
    }
}

/// One transaction's final record in the controller's own journal format (applied, verified, rolled back), as the
/// resident runtime archives it beside the study.
pub fn controller_journal_record(
    transaction: &str,
    action_id: &str,
    process: (u32, u64),
    window_unix: (u64, u64),
) -> Value {
    json!({
        "boot_id": "boot", "schema_version": 1, "state": "reverted",
        "experiment_id": transaction, "action_id": action_id,
        "target_identity": format!("pid:{}:starttime:{}:active_tasks:12", process.0, process.1),
        "verify_result": "rollback_verified",
        "rollback_token": { "kind": "cpu-affinity-restore-file", "restore_path": format!("restore-{transaction}.json"), "affected_tasks": 12 },
        "phase_started_unix_nanos": u128::from(window_unix.0) * 1_000_000_000,
        "updated_unix_nanos": u128::from(window_unix.1) * 1_000_000_000,
    })
}

/// The states one tested transaction is written in, in order: applying with its token, measuring, and the verified
/// rollback `controller_journal_record` describes.
pub fn controller_journal_history(
    transaction: &str,
    action_id: &str,
    process: (u32, u64),
    window_unix: (u64, u64),
) -> [Value; 3] {
    let last = controller_journal_record(transaction, action_id, process, window_unix);
    let earlier = |state: &str| {
        let mut record = last.clone();
        record["state"] = state.into();
        record["updated_unix_nanos"] = record["phase_started_unix_nanos"].clone();
        if let Some(fields) = record.as_object_mut() {
            fields.remove("verify_result");
        }
        record
    };
    [earlier("applying"), earlier("measuring"), last]
}

/// Report the end of `transaction` to the gate as the runtime does after a rollback its objective decided.
pub fn report_controller_end(gate: &mut super::action_gate::ActionGate, transaction: &str) {
    gate.note_ended(
        &stutter_core::ids::ExperimentId::new(transaction),
        (
            "reverted",
            "fixture objective decision",
            controller_evidence((4_000_000, 8_000_000)),
        ),
    );
}

/// The production comparison of two runnable populations whose delays are `(baseline_ns, candidate_ns)`, as the
/// controller records it.
pub fn controller_evidence((baseline_ns, candidate_ns): (u64, u64)) -> Value {
    use crate::autotune::{
        comparison::ExperimentDataQuality,
        experiment::WindowScore,
        objective::{ObjectiveComparisonInput, ObjectiveEvidence, ObjectiveKind, ObjectiveSignals},
    };
    let score = WindowScore {
        started_unix_nanos: 1,
        finished_unix_nanos: 2,
        interval_count: 5,
        scored_samples: 2_000,
        scored_task_count: 1,
        score: crate::scorer::StutterScore {
            frame_p99_ms: 12.0,
            ..Default::default()
        },
    };
    let signals = |delay_ns: u64| {
        let mut histogram = crate::metrics::LatencyHistogram::new();
        for _ in 0..2_000 {
            histogram.record(delay_ns);
        }
        let mut signals = ObjectiveSignals::from_window_score(&score);
        signals.set_runnable_latency_from_histogram(&histogram.snapshot(), delay_ns);
        signals.runnable_target_root_pid = Some(1234);
        signals.runnable_target_starttime_ticks = Some(1);
        signals.signal_quality.thermal = crate::autotune::objective::ObjectiveSignalQuality::Direct;
        signals.thermal_degraded = Some(false);
        signals.thermal_throttle_count = Some(0);
        signals.cpu_power_limited = Some(false);
        signals.gpu_power_limited = Some(false);
        signals
    };
    let evidence = ObjectiveEvidence::compare(ObjectiveComparisonInput {
        objective: ObjectiveKind::GameRunnableLatency,
        baseline: &score,
        candidate: &score,
        baseline_signals: &signals(baseline_ns),
        candidate_signals: &signals(candidate_ns),
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    });
    serde_json::to_value(evidence).unwrap_or_default()
}

/// The kernel state of a one-thread process as the gate reads it, before an action and after its restoration.
pub fn kernel_state_json(pid: u32, start_ticks: u64, uid: u32) -> Value {
    json!({
        "root_pid": pid,
        "cgroup": "0::/app.slice", "cpus_allowed": "0-15",
        "tasks": { pid.to_string(): "0-15" }, "identity": [start_ticks, uid],
        "processes": { pid.to_string(): { "parent_pid": 1, "start_ticks": start_ticks, "uid": uid, "cgroup": "0::/app.slice" } },
    })
}

/// A state readback showing the supported affinity action changed the target's effective mask.
pub fn kernel_state_applied_json(pid: u32, start_ticks: u64, uid: u32) -> Value {
    let mut state = kernel_state_json(pid, start_ticks, uid);
    state["cpus_allowed"] = json!("2-3");
    state["tasks"][pid.to_string()] = json!("2-3");
    state
}

/// The transaction name the worker exports for the controller's transaction `transaction`: the digest of the very token
/// `controller_journal_record` keeps.
pub fn worker_transaction_of(transaction: &str) -> String {
    let record = controller_journal_record(transaction, "", (0, 0), (0, 0));
    serde_json::from_value(record["rollback_token"].clone())
        .map(|token| crate::daemon::privilege::rollback_snapshot_digest(&token))
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "evidence_producers_tests.rs"]
mod tests;
