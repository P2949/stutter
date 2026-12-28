//! The CP-LONG action gate admits one authorized action on the frozen game process and observes
//! the normal controller and worker lifecycle until restoration is proven. It applies nothing itself.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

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
#[path = "action_gate_state.rs"]
mod state;
pub use state::{StateProbe, procfs_state_with_known_processes};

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

/// Kernel-visible process and thread placement captured independently of the worker.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct KernelState {
    #[serde(default)]
    pub root_pid: Option<u32>,
    pub cpus_allowed: String,
    pub cgroup: String,
    pub tasks: BTreeMap<u32, String>,
    #[serde(default)]
    pub processes: BTreeMap<u32, ProcessKernelState>,
    pub identity: Option<(u64, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessKernelState {
    pub parent_pid: u32,
    pub start_ticks: u64,
    pub uid: u32,
    pub cgroup: String,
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

/// One applied action's receipt: the frozen target, what the kernel showed before the apply and what
/// it shows after the restoration was accepted (equal, or the restoration was not accepted).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionReceipt {
    /// The controller's experiment (transaction) identity, when the manager reported one.
    pub transaction: Option<ExperimentId>,
    pub action: ResearchAction,
    pub target: ChildTarget,
    pub original: KernelState,
    pub applied: KernelState,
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
    /// The action-specific kernel readback that proved a treatment actually happened.
    applied_state: Option<KernelState>,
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
    superseded: bool,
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
    /// An unproven restoration whose every differing mask was set by someone else.
    pub superseded_externally: bool,
}

impl ActionGate {
    pub fn new(scope: ActionChildScope, tokens: TokenProbe) -> Self {
        Self {
            scope: Some(scope),
            state: State::Idle,
            tokens,
            state_probe: None,
            baseline: None,
            applied_state: None,
            receipts: Vec::new(),
            applied_to: Vec::new(),
            last_end: None,
            requests: Default::default(),
            transaction: None,
            target: None,
            foreign: false,
            superseded: false,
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
            applied_state: None,
            receipts: Vec::new(),
            applied_to: Vec::new(),
            last_end: None,
            requests: Default::default(),
            transaction: None,
            target: None,
            foreign: false,
            superseded: false,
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
        self.superseded = false;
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
            if let Some(scope) = &self.scope {
                self.carried.extend(scope.settled().iter().copied());
            }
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
            Some(probe) => match probe(u32::from(target.pid), &[]) {
                Some(state)
                    if state
                        .identity
                        .is_none_or(|identity| identity == (target.start_ticks, target.uid)) =>
                {
                    Some((target, state))
                }
                Some(_) => return false,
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
                self.applied_state = None;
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
                    self.transaction = view.holdings.first().map(|held| held.experiment_id.clone());
                    if let Some(applied_state) = self.observed_action_state(action) {
                        self.applied_state = Some(applied_state);
                        self.applied_clock = observation_clock;
                        self.applied_at = Some(
                            self.applied_clock
                                .map(|clock| clock.realtime_ns / 1_000_000_000)
                                .unwrap_or_else(|| (self.clock)()),
                        );
                        self.applied_to.extend(self.target.zip(self.applied_at));
                        self.measured = view.holdings.first().and_then(|held| held.measurement);
                        self.measure_from_clock = None;
                        self.measure_until_clock = None;
                        self.last_observation_clock = self.applied_clock;
                        self.with_scope(|scope| scope.applied(grant, true));
                        State::Running(action)
                    } else {
                        // A controller phase is not a kernel witness. Without an action-specific
                        // state change, this attempt cannot be called a treatment.
                        self.foreign = true;
                        self.with_scope(|scope| scope.applied(grant, false));
                        self.restore_if_proven(action, &view)
                    }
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

    fn observed_action_state(&self, action: ResearchAction) -> Option<KernelState> {
        let (Some(probe), Some((target, original))) = (&self.state_probe, &self.baseline) else {
            return None;
        };
        let known_processes = original.processes.keys().copied().collect::<Vec<_>>();
        let current = probe(u32::from(target.pid), &known_processes)?;
        if current
            .identity
            .is_some_and(|identity| identity != (target.start_ticks, target.uid))
        {
            return None;
        }
        let effect = match action {
            ResearchAction::CpuAffinityProfile => {
                current.cpus_allowed != original.cpus_allowed
                    || original.tasks.iter().any(|(tid, cpus)| {
                        current
                            .tasks
                            .get(tid)
                            .is_some_and(|current| current != cpus)
                    })
            }
            ResearchAction::CgroupPlacement => {
                current.cgroup != original.cgroup
                    || original.processes.iter().any(|(pid, before)| {
                        current
                            .processes
                            .get(pid)
                            .is_some_and(|after| after.cgroup != before.cgroup)
                    })
            }
        };
        effect.then_some(current)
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
                let known_processes = original.processes.keys().copied().collect::<Vec<_>>();
                let now = probe(u32::from(target.pid), &known_processes);
                let superseded = now
                    .as_ref()
                    .zip(self.applied_state.as_ref())
                    .is_some_and(|(now, applied)| now.superseded_externally(original, applied));
                if superseded && !self.superseded {
                    log::warn!(
                        "research target {} was changed by something else: its restoration cannot be proven, so the stop stays pending",
                        u32::from(target.pid)
                    );
                }
                self.superseded = superseded;
                match now.filter(|now| now.restored_to(original)) {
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
                if self.applied_at.is_some() {
                    if let Some(applied) = self.applied_state.take() {
                        self.receipts.push(ActionReceipt {
                            transaction,
                            ended,
                            action,
                            target,
                            original,
                            applied,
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
                    } else {
                        self.foreign = true;
                    }
                } else {
                    self.transaction = None;
                    self.permitted_at = None;
                    self.applied_state = None;
                    self.applied_clock = None;
                    self.measured = None;
                    self.measure_from_clock = None;
                    self.measure_until_clock = None;
                }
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
            superseded_externally: self.superseded,
        }
    }
}

#[cfg(test)]
#[path = "action_gate_tests.rs"]
mod tests;
