//! The CP-LONG action gate admits one authorized action on the frozen game process and observes
//! the normal controller and worker lifecycle until restoration is proven. It applies nothing itself.

use std::sync::{Arc, Mutex};

use stutter_core::ids::{ExperimentId, Pid};

use super::{
    ResearchAction,
    action_child::{ActionChildScope, ActionGrant, ActionRequest, ChildTarget, Decision},
};

#[path = "action_gate_clock.rs"]
mod clock;
#[path = "action_gate_process.rs"]
mod process;
pub use process::process_identity;

/// One applied or kept action the experiment manager holds: which experiment (the controller's
/// transaction), which supported action, on which process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    pub experiment_id: ExperimentId,
    pub action: Option<ResearchAction>,
    pub pid: Option<Pid>,
    /// The seconds the controller scores this experiment (after washout, until it decides), while it is being measured.
    pub measurement: Option<(u64, u64)>,
}

/// What the experiment manager and worker report after an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateView {
    /// Every action the manager holds (active or kept). Empty when the caller cannot attribute them;
    /// the aggregate counts below still apply.
    pub holdings: Vec<Holding>,
    /// An experiment is applied and being measured.
    pub experiment_active: bool,
    /// Actions the controller kept (they stay applied until released).
    pub kept_actions: usize,
    /// Worker transactions still outstanding; `None` when the worker cannot say.
    pub outstanding_tokens: Option<u32>,
}

enum State {
    Idle,
    /// A candidate was permitted; the apply happens within the same event.
    Requested(ActionGrant, ResearchAction),
    /// Applied and under measurement.
    Running(ResearchAction),
    /// Kept by the controller; stays applied until released.
    Kept(ResearchAction),
    /// Undone by the controller; waiting for the worker to hold no token.
    Restoring(ResearchAction),
}

/// Reads the worker's outstanding transaction count (`None` when it cannot say).
pub type TokenProbe = Box<dyn Fn() -> Option<u32> + Send>;

/// The kernel-visible placement of a process that the two supported actions change.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KernelState {
    /// The leader's allowed-CPU list.
    pub cpus_allowed: String,
    pub cgroup: String,
    /// Every thread's allowed-CPU list, by thread id (the actions change the whole game tree).
    pub tasks: std::collections::BTreeMap<u32, String>,
    /// The process's start time and owner, read fresh with the rest (`None` from a fake probe).
    pub identity: Option<(u64, u32)>,
}

impl KernelState {
    /// This state is the original one: the same cgroup and leader placement, the same process
    /// (start time and owner, when the original recorded them), and every thread the original saw
    /// that still exists back on its own CPUs. A thread that has since exited is not a difference.
    pub fn restored_to(&self, original: &KernelState) -> bool {
        self.cgroup == original.cgroup
            && self.cpus_allowed == original.cpus_allowed
            && (original.identity.is_none() || self.identity == original.identity)
            && original
                .tasks
                .iter()
                .all(|(tid, cpus)| self.tasks.get(tid).is_none_or(|now| now == cpus))
    }
}

/// Reads a process's kernel state independently of the worker (`None`: cannot say).
pub type StateProbe = Box<dyn Fn(u32) -> Option<KernelState> + Send>;

/// The state from `/proc`: the allowed-CPU list and the cgroup membership.
pub fn procfs_state(pid: u32) -> Option<KernelState> {
    // The same process (pid, start time, owner) must hold before and after the capture: a pid that was
    // recycled while the threads were being read would otherwise yield a state of two processes.
    let before = process_identity(pid);
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let cpus = status
        .lines()
        .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?
        .trim()
        .to_owned();
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    // Every thread of the process, bounded. A thread that exited while reading is gone; one that is
    // still listed but cannot be read, an enumeration that fails part-way, or a process with more
    // threads than the bound leaves the whole state unknown rather than a partial answer.
    let listed = task_entries(
        std::fs::read_dir(format!("/proc/{pid}/task"))
            .ok()?
            .map(|entry| entry.map(|entry| (entry.file_name(), entry.path()))),
        MAX_TASKS,
    )?;
    let tasks = parse_tasks(
        listed
            .into_iter()
            .map(|(tid, path)| (tid, std::fs::read_to_string(path.join("status")))),
    )?;
    let identity = steady_identity(before, process_identity(pid));
    Some(KernelState {
        cpus_allowed: cpus,
        cgroup: cgroup.trim().to_owned(),
        tasks,
        identity: Some(identity?),
    })
}

/// Whether a read error says the thread no longer exists: its `/proc` entry is gone (`NotFound`) or the
/// kernel reports the task has exited while its file was being read (`ESRCH`). Either way it is an
/// exited thread, not an unreadable live one.
fn thread_is_gone(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(libc::ESRCH)
}

/// The most threads one process's state is read for; more is unknown, never a truncated answer.
const MAX_TASKS: usize = 4096;

/// The threads of a process from its `task` directory listing, as (thread id, directory). An entry
/// that vanished while listing is gone; any other listing error, a name that is not a thread id, or
/// more than `max` entries makes the whole answer `None`.
fn task_entries(
    entries: impl Iterator<Item = std::io::Result<(std::ffi::OsString, std::path::PathBuf)>>,
    max: usize,
) -> Option<Vec<(u32, std::path::PathBuf)>> {
    let mut listed = Vec::new();
    for entry in entries {
        let (name, path) = match entry {
            Ok(entry) => entry,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        if listed.len() >= max {
            return None;
        }
        listed.push((name.to_str()?.parse::<u32>().ok()?, path));
    }
    Some(listed)
}

/// The identity of a process observed to be the same before and after a capture, `None` when either
/// observation failed or they differ.
fn steady_identity(before: Option<ChildTarget>, after: Option<ChildTarget>) -> Option<(u64, u32)> {
    let (before, after) = (before?, after?);
    (before == after).then_some((before.start_ticks, before.uid))
}

/// The allowed-CPU list of every thread from its status text. A thread whose status vanished (it
/// exited) is skipped; one that fails to read for any other reason makes the whole answer `None`:
/// an unreadable live thread must not look like an exited one.
fn parse_tasks(
    items: impl Iterator<Item = (u32, std::io::Result<String>)>,
) -> Option<std::collections::BTreeMap<u32, String>> {
    let mut tasks = std::collections::BTreeMap::new();
    for (tid, text) in items {
        let text = match text {
            Ok(text) => text,
            Err(error) if thread_is_gone(&error) => continue,
            Err(_) => return None,
        };
        let list = text
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))?;
        tasks.insert(tid, list.trim().to_owned());
    }
    Some(tasks)
}

/// One applied action's receipt: the frozen target, what the kernel showed before the apply and what
/// it shows after the restoration was accepted (equal, or the restoration was not accepted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionReceipt {
    /// The controller's experiment (transaction) identity, when the manager reported one.
    pub transaction: Option<ExperimentId>,
    pub action: ResearchAction,
    pub target: ChildTarget,
    pub original: KernelState,
    pub restored: KernelState,
    /// When the action was permitted, when it was first shown held by the manager, and when its restoration was
    /// accepted (unix seconds), in that order.
    pub permitted_unix: u64,
    pub applied_unix: u64,
    pub settled_unix: u64,
    /// Bracketed monotonic/realtime evidence captured when the manager first showed the action held and when restoration
    /// was accepted. These samples let replay compare gate boundaries with the monitor's source-clock generation.
    pub applied_clock: Option<crate::metrics::source_clock::ClockBracket>,
    pub settled_clock: Option<crate::metrics::source_clock::ClockBracket>,
    /// The controller's own scored window for this transaction, when it reported one.
    pub measured: Option<(u64, u64)>,
    /// Samples on either side of the controller's scheduled measurement boundaries, in the same clock domain as
    /// apply/restoration. Missing either crossing makes the treated population unplaceable during replay.
    pub measure_from_clock: Option<[crate::metrics::source_clock::ClockBracket; 2]>,
    pub measure_until_clock: Option<[crate::metrics::source_clock::ClockBracket; 2]>,
    /// How the controller said this experiment ended (`kept`, `reverted`, `faulted`), why, and the baseline and
    /// candidate signals its objective decided on. `None` when it never said: an experiment that merely disappeared is
    /// not a measured decision.
    pub ended: Option<(String, String, serde_json::Value)>,
    /// The most worker tokens outstanding while the action was applied: at least one, or the root worker never
    /// committed anything for it.
    pub peak_tokens: u32,
}

#[path = "action_gate_evidence.rs"]
mod evidence_json;
#[path = "action_gate_release.rs"]
mod release;
pub use release::holds_stop;

pub struct ActionGate {
    /// `None` until an action child arms the gate on the sighted game process; unarmed, nothing is
    /// ever permitted.
    scope: Option<ActionChildScope>,
    state: State,
    tokens: TokenProbe,
    /// Independent kernel-state reader; without one no restoration can be proven against the kernel.
    state_probe: Option<StateProbe>,
    /// What the target's kernel state was when the action was permitted.
    baseline: Option<(ChildTarget, KernelState)>,
    receipts: Vec<ActionReceipt>,
    /// Every game an action was seen applied to since arming, and when: a failed attempt leaves no completed evidence,
    /// and its controller and worker records are still owed to the study.
    applied_to: Vec<(ChildTarget, u64)>,
    /// The controller's last report of how an experiment ended: its identity, how and why.
    last_end: Option<(ExperimentId, String, String, serde_json::Value)>,
    /// What the campaign asks the runtime to give back (see `release`).
    requests: release::Requests,
    /// The controller experiment the permitted action became (captured when it was first seen applied).
    transaction: Option<ExperimentId>,
    /// The frozen process of the permitted action.
    target: Option<ChildTarget>,
    /// Something other than the permitted action on the frozen process was held while the gate was
    /// busy: the evidence cannot be attributed to the permitted action (sticky).
    foreign: bool,
    /// In a within-source study only attempts treated On may have an action applied; every other
    /// study leaves this true.
    attempt_on: bool,
    /// What earlier attempts' scopes settled in this child (each On attempt is its own process and its
    /// own scope; their outcomes accumulate here).
    carried: Vec<(ResearchAction, Decision)>,
    /// The timeline of the action in flight: when it was permitted, when the manager first showed it held, and the
    /// most worker tokens seen outstanding while it was. They become the receipt's worker-transaction evidence.
    permitted_at: Option<u64>,
    applied_at: Option<u64>,
    applied_clock: Option<crate::metrics::source_clock::ClockBracket>,
    measured: Option<(u64, u64)>,
    measure_from_clock: Option<[crate::metrics::source_clock::ClockBracket; 2]>,
    measure_until_clock: Option<[crate::metrics::source_clock::ClockBracket; 2]>,
    last_observation_clock: Option<crate::metrics::source_clock::ClockBracket>,
    peak_tokens: u32,
    /// The wall clock the timeline is read from (replaceable for tests).
    clock: Box<dyn Fn() -> u64 + Send>,
    /// Monotonic/realtime samples for the gate boundaries (replaceable by deterministic fixtures).
    clock_bracket: Box<dyn Fn() -> Option<crate::metrics::source_clock::ClockBracket> + Send>,
}

fn wall_clock() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

impl std::fmt::Debug for ActionGate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActionGate")
            .field("busy", &self.is_busy())
            .field("armed", &self.is_armed())
            .finish_non_exhaustive()
    }
}

/// Shared between the funnel (which arms it and reads its evidence) and the runtime (which asks
/// it for permission and reports what happened).
pub type SharedActionGate = Arc<Mutex<ActionGate>>;

/// What the gate saw, for the study's stage evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateEvidence {
    /// Actions that were applied, decided and whose restoration was proven.
    pub settled: Vec<(ResearchAction, Decision)>,
    /// Nothing applied or pending: every granted action was restored (or never applied).
    pub clean: bool,
    /// Each proven restoration, with the kernel state before the apply and after the restore.
    pub receipts: Vec<ActionReceipt>,
    /// Every settled action was compared against the target's own kernel state (not just a zero
    /// worker-token count).
    pub kernel_state_proven: bool,
}

impl ActionGate {
    pub fn new(scope: ActionChildScope, tokens: TokenProbe) -> Self {
        Self {
            scope: Some(scope),
            state: State::Idle,
            tokens,
            state_probe: None,
            baseline: None,
            receipts: Vec::new(),
            applied_to: Vec::new(),
            last_end: None,
            requests: Default::default(),
            transaction: None,
            target: None,
            foreign: false,
            attempt_on: true,
            carried: Vec::new(),
            permitted_at: None,
            applied_at: None,
            applied_clock: None,
            measured: None,
            measure_from_clock: None,
            measure_until_clock: None,
            last_observation_clock: None,
            peak_tokens: 0,
            clock: Box::new(wall_clock),
            clock_bracket: Box::new(crate::metrics::source_clock::ClockBracket::sample),
        }
    }

    /// Read the timeline from this clock instead of the wall clock.
    pub fn with_clock(mut self, clock: Box<dyn Fn() -> u64 + Send>) -> Self {
        self.clock = clock;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_clock_bracket_sampler(
        mut self,
        sample: Box<dyn Fn() -> Option<crate::metrics::source_clock::ClockBracket> + Send>,
    ) -> Self {
        self.clock_bracket = sample;
        self
    }

    /// Prove restorations against the target's own kernel state, read independently of the worker.
    pub fn with_state_probe(mut self, probe: StateProbe) -> Self {
        self.state_probe = Some(probe);
        self
    }

    /// A gate that permits nothing until it is armed.
    pub fn unarmed(tokens: TokenProbe) -> Self {
        Self {
            scope: None,
            state: State::Idle,
            tokens,
            state_probe: None,
            baseline: None,
            receipts: Vec::new(),
            applied_to: Vec::new(),
            last_end: None,
            requests: Default::default(),
            transaction: None,
            target: None,
            foreign: false,
            attempt_on: true,
            carried: Vec::new(),
            permitted_at: None,
            applied_at: None,
            applied_clock: None,
            measured: None,
            measure_from_clock: None,
            measure_until_clock: None,
            last_observation_clock: None,
            peak_tokens: 0,
            clock: Box::new(wall_clock),
            clock_bracket: Box::new(crate::metrics::source_clock::ClockBracket::sample),
        }
    }

    /// Arm the gate for one action child. Refused while a previous child's action is outstanding.
    pub fn arm(&mut self, scope: ActionChildScope) -> bool {
        if self.is_busy() {
            return false;
        }
        self.receipts.clear();
        self.applied_to.clear();
        self.carried.clear();
        self.foreign = false;
        self.requests = Default::default();
        self.attempt_on = true;
        self.scope = Some(scope);
        true
    }

    /// The next attempt is a new game process: move the gate onto it. Refused while an action is
    /// outstanding or when unarmed; what earlier attempts settled is kept, and the evidence (receipts,
    /// attribution) carries on.
    pub fn rebind(&mut self, target: ChildTarget) -> bool {
        if self.is_busy() {
            return false;
        }
        let Some(next) = self
            .scope
            .as_ref()
            .and_then(|scope| scope.retargeted(target))
        else {
            return false;
        };
        if let Some(previous) = self.scope.as_ref() {
            self.carried.extend(previous.settled().iter().copied());
        }
        self.requests = Default::default();
        self.scope = Some(next);
        true
    }

    /// Whether the attempt now running is one the action may be applied in (a treatment study's
    /// attempts treated Off are not).
    pub fn set_attempt_on(&mut self, on: bool) {
        self.attempt_on = on;
    }

    pub fn is_armed(&self) -> bool {
        self.scope.is_some()
    }

    /// The action child ended: the gate is disarmed and what it saw is returned. A child that left an
    /// action outstanding is not clean (and the gate stays busy until it is restored).
    pub fn disarm(&mut self) -> GateEvidence {
        let evidence = self.evidence();
        if evidence.clean {
            self.scope = None;
        }
        evidence
    }

    /// Report the experiment manager's state after an event; the worker's token count is read here.
    pub fn observe_runtime(&mut self, experiment_active: bool, kept_actions: usize) {
        self.observe_holdings(experiment_active, kept_actions, Vec::new());
    }

    /// As `observe_runtime`, with every action the manager holds so each can be attributed.
    pub fn observe_holdings(
        &mut self,
        experiment_active: bool,
        kept_actions: usize,
        holdings: Vec<Holding>,
    ) {
        let outstanding_tokens = (self.tokens)();
        self.observe(GateView {
            holdings,
            experiment_active,
            kept_actions,
            outstanding_tokens,
        });
    }

    fn with_scope<R>(&mut self, f: impl FnOnce(&mut ActionChildScope) -> R) -> Option<R> {
        self.scope.as_mut().map(f)
    }

    /// Whether an action is outstanding (granted, applied, kept or being restored).
    pub fn is_busy(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Permission for the normal controller to apply a candidate. Only an authorized game action
    /// on the frozen process, inside the window, one at a time, is permitted; everything else is
    /// refused exactly as the blanket suppression did.
    pub fn permit(
        &mut self,
        action: Option<ResearchAction>,
        target: ChildTarget,
        now_unix: u64,
    ) -> bool {
        let Some(action) = action else { return false };
        if !self.attempt_on || self.requests.stopping || !matches!(self.state, State::Idle) {
            return false;
        }
        // With a state probe the original state is captured first; a target whose state cannot be read
        // cannot have its restoration proven, so nothing is applied to it.
        let baseline = match &self.state_probe {
            Some(probe) => match probe(u32::from(target.pid)) {
                Some(state) => Some((target, state)),
                None => return false,
            },
            None => None,
        };
        let Some(scope) = self.scope.as_mut() else {
            return false;
        };
        match scope.authorize(ActionRequest {
            action,
            target,
            now_unix,
        }) {
            Ok(grant) => {
                self.baseline = baseline;
                self.target = Some(target);
                self.transaction = None;
                self.permitted_at = Some(now_unix);
                self.applied_at = None;
                self.applied_clock = None;
                self.measured = None;
                self.measure_from_clock = None;
                self.measure_until_clock = None;
                self.last_observation_clock = None;
                self.peak_tokens = 0;
                self.state = State::Requested(grant, action);
                true
            }
            Err(_) => false,
        }
    }

    /// Report what the experiment manager and worker show after an event.
    pub fn observe(&mut self, view: GateView) {
        if !self.attributable(&view) {
            self.foreign = true;
            return;
        }
        let observation_clock = (self.clock_bracket)();
        self.capture_measurement_boundaries(observation_clock);
        if !matches!(self.state, State::Idle) {
            self.peak_tokens = self.peak_tokens.max(view.outstanding_tokens.unwrap_or(0));
        }
        let state = std::mem::replace(&mut self.state, State::Idle);
        self.state = match state {
            State::Idle => State::Idle,
            State::Requested(grant, action) => {
                if view.experiment_active || view.kept_actions > 0 {
                    self.applied_clock = observation_clock;
                    self.applied_at = Some(
                        self.applied_clock
                            .map(|clock| clock.realtime_ns / 1_000_000_000)
                            .unwrap_or_else(|| (self.clock)()),
                    );
                    self.applied_to.extend(self.target.zip(self.applied_at));
                    self.transaction = view.holdings.first().map(|held| held.experiment_id.clone());
                    self.measured = view.holdings.first().and_then(|held| held.measurement);
                    self.measure_from_clock = None;
                    self.measure_until_clock = None;
                    self.last_observation_clock = self.applied_clock;
                    // The normal path verified its own apply before starting the experiment.
                    self.with_scope(|scope| scope.applied(grant, true));
                    State::Running(action)
                } else {
                    // The controller declined or failed to apply: nothing changed.
                    self.with_scope(|scope| scope.not_applied(grant));
                    State::Idle
                }
            }
            State::Running(action) => {
                if view.experiment_active {
                    State::Running(action)
                } else if view.kept_actions > 0 {
                    self.with_scope(|scope| scope.decide(Decision::Keep));
                    State::Kept(action)
                } else {
                    self.with_scope(|scope| scope.decide(Decision::Revert));
                    self.restore_if_proven(action, &view)
                }
            }
            State::Kept(action) => {
                if view.kept_actions == 0 {
                    // Released by the controller (its own rollback path verified the restore).
                    self.restore_if_proven(action, &view)
                } else {
                    State::Kept(action)
                }
            }
            State::Restoring(action) => self.restore_if_proven(action, &view),
        };
    }

    /// Every action the manager holds belongs to the permitted action on the frozen process, and to
    /// one controller experiment. Idle gates attribute nothing, so they accept any view.
    fn attributable(&self, view: &GateView) -> bool {
        // An experiment or kept action reported with nothing identifying it cannot be attributed.
        let held = view.experiment_active || view.kept_actions > 0;
        if held
            && view.holdings.is_empty()
            && matches!(
                self.state,
                State::Requested(..) | State::Running(_) | State::Kept(_)
            )
        {
            return false;
        }
        let Some(action) = (match &self.state {
            State::Idle => return true,
            State::Requested(_, action)
            | State::Running(action)
            | State::Kept(action)
            | State::Restoring(action) => Some(*action),
        }) else {
            return true;
        };
        let pid = self.target.map(|target| target.pid);
        view.holdings.iter().all(|held| {
            held.action == Some(action)
                && held.pid == pid
                && self
                    .transaction
                    .as_ref()
                    .is_none_or(|id| *id == held.experiment_id)
        })
    }

    /// The restoration is accepted only when the worker also holds no token.
    fn restore_if_proven(&mut self, action: ResearchAction, view: &GateView) -> State {
        // A zero token count is the worker's word; the target's own kernel state must also be the
        // original one.
        let restored = match (&self.state_probe, &self.baseline) {
            // Qualifying evidence names its experiment: a restoration that cannot be attributed to one
            // is never accepted.
            (Some(_), Some(_)) if self.transaction.is_none() => return State::Restoring(action),
            (Some(probe), Some((target, original))) => {
                match probe(u32::from(target.pid)).filter(|now| now.restored_to(original)) {
                    Some(now) => Some((*target, original.clone(), now)),
                    None => return State::Restoring(action),
                }
            }
            _ => None,
        };
        if view.outstanding_tokens == Some(0)
            && self
                .with_scope(|scope| scope.restored(true))
                .unwrap_or(false)
        {
            if let Some((target, original, restored)) = restored {
                let transaction = self.transaction.take();
                let ended = self.end_of(transaction.as_ref());
                let settled_clock = (self.clock_bracket)();
                let settled_unix = settled_clock
                    .map(|clock| clock.realtime_ns / 1_000_000_000)
                    .unwrap_or_else(|| (self.clock)());
                self.receipts.push(ActionReceipt {
                    transaction,
                    ended,
                    action,
                    target,
                    original,
                    restored,
                    permitted_unix: self.permitted_at.take().unwrap_or(0),
                    applied_unix: self.applied_at.take().unwrap_or(0),
                    settled_unix,
                    applied_clock: self.applied_clock.take(),
                    settled_clock,
                    measured: self.measured.take(),
                    measure_from_clock: self.measure_from_clock.take(),
                    measure_until_clock: self.measure_until_clock.take(),
                    peak_tokens: self.peak_tokens,
                });
            }
            State::Idle
        } else {
            State::Restoring(action)
        }
    }

    pub fn evidence(&self) -> GateEvidence {
        GateEvidence {
            settled: self
                .carried
                .iter()
                .copied()
                .chain(
                    self.scope
                        .as_ref()
                        .into_iter()
                        .flat_map(|scope| scope.settled().iter().copied()),
                )
                .collect(),
            clean: self.scope.as_ref().is_none_or(ActionChildScope::is_clean)
                && matches!(self.state, State::Idle)
                && !self.foreign,
            kernel_state_proven: self.state_probe.is_some()
                && !self.foreign
                && !self.receipts.is_empty()
                && self.receipts.len()
                    == self.carried.len()
                        + self.scope.as_ref().map_or(0, |scope| scope.settled().len()),
            receipts: self.receipts.clone(),
        }
    }
}

#[cfg(test)]
#[path = "action_gate_tests.rs"]
mod tests;
