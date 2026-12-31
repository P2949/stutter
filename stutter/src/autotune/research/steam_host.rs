//! The real `AttemptHost` state logic over a narrow `SteamPort`. Only the port touches Steam, the
//! desktop or the game; this layer decides safe-window gating, one launch per attempt, and how an
//! exit without a fresh native result is classified. The production port is qualified separately
//! against a live Steam in a safe window.

use std::path::PathBuf;

use super::{
    AttemptSlot,
    action_gate::{SharedActionGate, holds_stop},
    dispatch_context::{ArmSpec, DispatchContextV1},
    driver::{AttemptHost, IdleRecheck, Progress},
    features,
    report::AttemptEvidenceV1,
};

#[derive(Clone, Debug, PartialEq)]
pub enum GameState {
    /// Steam accepted the launch but no game process is attributable yet.
    Starting,
    Running,
    /// A native result passed file verification against the supplied launch observations.
    /// The observation source must independently establish their authenticity.
    Result {
        completion: Box<super::cyberpunk::CyberpunkBenchmarkCompletion>,
    },
    InvalidNativeResult,
    /// The desktop became occupied or its idle observation expired.
    DesktopInterrupted,
    /// The GPU hung or was reset during the attempt: the result is void and the device is suspect.
    GpuReset,
    /// The compositor went away during the attempt.
    CompositorLost,
    /// The game process tree ended without a fresh native result.
    ExitedWithoutResult,
    /// Something contradicted the launch identity (wrong game, wrong tool, second game).
    IdentityMismatch,
}

/// A last safety read taken right before dispatch: the typed refusal code, or `None` when the host is still safe.
/// A temperature reading and the critical limits read with it.
type ThermalPair = (
    super::thermal::ThermalReading,
    super::thermal::ThermalReading,
);

pub type DispatchRecheck = Box<dyn Fn() -> Option<&'static str> + Send>;

pub trait SteamPort {
    /// Hand the port a read to repeat after its slow health verification (default: none).
    /// The directory holding one cache tree per arm.
    fn study_cache_root(&self) -> Option<std::path::PathBuf> {
        None
    }
    fn set_dispatch_recheck(&mut self, _recheck: Option<DispatchRecheck>) {}
    fn observe_idle_recheck(&mut self, _recheck: Option<IdleRecheck>) {}
    fn observe_desktop_idle(&mut self, idle_at: Option<std::time::Instant>);
    fn observe_user_input_idle(&mut self, input_idle_at: Option<std::time::Instant>);
    fn observe_compositor_lost(&mut self, _lost: bool) {}
    /// Objectively free of unrelated user or game work; never forced.
    fn safe_window(&mut self) -> bool;
    /// A durable health stop is on record.
    fn health_blocked(&mut self) -> bool {
        false
    }
    /// CPU-pressure experiments are withheld by the platform-health disposition.
    fn cpu_pressure_withheld(&mut self) -> bool {
        false
    }
    /// The sighted game process of the current attempt, once attested (`None` before).
    fn game_process(&mut self) -> Option<super::action_child::ChildTarget> {
        None
    }
    /// What the sighted game has mapped right now.
    fn loaded_runtime_now(&mut self) -> Option<super::loaded_runtime::LoadedRuntime> {
        None
    }
    /// Resolve the exact installed tool directory for the arm, or fail closed.
    fn tool_dir(&mut self, slot: &AttemptSlot) -> anyhow::Result<PathBuf>;
    fn study_compat_data(&self) -> PathBuf;
    fn library_paths(&self) -> (PathBuf, PathBuf);
    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()>;
    fn state(&mut self) -> GameState;
    /// Stop only the process tree this port launched. Must be idempotent.
    fn stop(&mut self) -> anyhow::Result<()>;
    /// One bounded step of settling the launched tree: `Settled` when the independent witness proves it gone,
    /// `Pending` while the port's settlement window is still open, `Unsettled` once it is not. The default is the
    /// blocking `stop`, for ports with nothing to wait for.
    fn stop_step(&mut self) -> StopStep {
        if self.stop().is_ok() {
            StopStep::Settled
        } else {
            StopStep::Unsettled
        }
    }
}

/// The result of one settlement step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopStep {
    Settled,
    Pending,
    Unsettled,
}

pub struct SteamAttemptHost<P: SteamPort> {
    port: P,
    current: Option<u32>,
    /// An attempt whose outcome is decided but whose launched tree is not yet proven gone.
    settling: Option<Progress>,
    /// The factors enabled for the attempts that follow; empty is the observe-only baseline.
    factors: Vec<super::ResearchFactor>,
    /// The running study's per-attempt treatments (none: the attempts are Proton arms).
    treatments: Option<Vec<super::Treatment>>,
    /// The arm's frozen installation, to bind the mapped runtime to when the result arrives.
    tool_dir: Option<PathBuf>,
    /// The running attempt only initializes its arm's prefix (`DispatchContextV1.intent.initialization`).
    initializing: bool,
    current_arm: Option<super::ProtonSource>,
    warm_since: Option<std::time::Instant>,
    init_settle: std::time::Duration,
    /// Where the kernel's hwmon files are read (replaceable for tests).
    hwmon_root: PathBuf,
    /// Actions held on the running game, which must be given back before it is stopped.
    stop_hold: Option<SharedActionGate>,
    /// The temperatures when the running attempt launched.
    thermal_start: Option<(
        super::thermal::ThermalReading,
        super::thermal::ThermalReading,
    )>,
    /// The last temperatures read by the final dispatch check, just before the game was started: the sample the
    /// launch actually rested on, which replaces the earlier start read when the attempt finishes.
    thermal_dispatch_read: std::sync::Arc<std::sync::Mutex<Option<ThermalPair>>>,
    /// Whether the machine slept since the attempt was launched.
    suspend: suspend_watch::SuspendWatch,
    /// The running study's declared managed capture, the attempt's own capture, and whether it is bound to the game.
    instrumentation: Option<super::managed_capture::InstrumentationContractV1>,
    capture: Option<super::managed_capture::AttemptCaptureV1>,
    capture_bound: bool,
    /// The band a confirmation holds its attempts to, the wait the host may spend settling into it, and since when the
    /// current launch has been held back.
    thermal_gate: Option<super::thermal_admission::ThermalGate>,
    thermal_held_since: Option<std::time::Instant>,
    /// Set once the wait spent its whole budget without settling: terminal for the study, never retried.
    thermal_terminal: Option<&'static str>,
}

#[path = "steam_host_init.rs"]
mod init;
/// Whether the machine slept during an attempt.
#[path = "suspend_watch.rs"]
pub(crate) mod suspend_watch;

impl<P: SteamPort> SteamAttemptHost<P> {
    /// The study's factors and whether this attempt runs them On. A within-source Off attempt runs
    /// the catalog's explicit control environment for the same factors, never an empty one: for
    /// NTSync the control is `PROTON_NO_NTSYNC=1`, and an empty environment would give both arms
    /// the same one.
    fn factors_for(&self, slot: &AttemptSlot) -> (Vec<super::ResearchFactor>, bool) {
        let off = self
            .treatments
            .as_ref()
            .and_then(|treatments| treatments.get(slot.index as usize))
            .is_some_and(|treatment| *treatment == super::Treatment::Off);
        (self.factors.clone(), !off)
    }

    /// The port's stop step, taken only once no action is held on the game: it is restored while it can still be read.
    fn held_stop_step(&mut self) -> StopStep {
        if self.stop_hold.as_ref().is_some_and(holds_stop) {
            return StopStep::Pending;
        }
        self.port.stop_step()
    }

    /// One settlement step for an attempt whose outcome is already decided. `Settled` delivers the outcome;
    /// `Pending` keeps it and the attempt running (ownership is retained, nothing is reported); a settlement that
    /// cannot be proven within the port's window fails the attempt as unresolved ownership.
    pub(super) fn after_settlement(&mut self, outcome: Progress) -> Progress {
        match self.held_stop_step() {
            StopStep::Settled => {
                self.current = None;
                outcome
            }
            StopStep::Pending => {
                self.settling = Some(outcome);
                Progress::Running
            }
            StopStep::Unsettled => Progress::Failed {
                class: crate::autotune::research::driver::FailureClass::OwnershipUnresolved,
                code: "SettlementUnverified".into(),
            },
        }
    }

    /// Whether the machine is readable, away from its limits and steady (inside the study's frozen band when it has one), so
    /// the next attempt may start. A sensor that cannot be read is never admitted. A host that was never given a gate (no
    /// study driver installed one) admits.
    /// Whether the GPU hotspot is near its limit or unreadable, which holds an attempt back whatever the band says.
    fn junction_blocks(hwmon_root: &std::path::Path) -> bool {
        use super::thermal::Junction;
        let state = super::thermal::junction(hwmon_root);
        if matches!(state, Junction::NearLimit | Junction::Unreadable) {
            log::warn!("thermal_junction_blocks state={state:?}");
        }
        matches!(state, Junction::NearLimit | Junction::Unreadable)
    }

    fn thermal_admits(&mut self) -> bool {
        use super::thermal_admission::{Admission, Deferral};
        if self.thermal_gate.is_none() {
            return true;
        }
        if self.thermal_terminal.is_some() {
            return false;
        }
        // The wait is measured from the first refusal and is never restarted by a later invalid reading (A46-07).
        let held = self
            .thermal_held_since
            .get_or_insert_with(std::time::Instant::now)
            .elapsed();
        let Some(gate) = self.thermal_gate.as_mut() else {
            return true;
        };
        // The hotspot channel reaches its limit before the edge channel the bands use: never start next to it. It is a
        // typed deferral with the same finite wait as every other, and the steadiness gathered so far is not kept across it.
        let admission = if Self::junction_blocks(&self.hwmon_root) {
            gate.reset();
            Admission::Defer(Deferral::NearCriticalLimit)
        } else {
            gate.observe(
                super::thermal::read(&self.hwmon_root),
                super::thermal::read_limits(&self.hwmon_root),
                held,
            )
        };
        if admission == Admission::Admit {
            self.thermal_held_since = None;
            gate.reset();
            return true;
        }
        if let Admission::Defer(deferral) = admission {
            log::warn!(
                "thermal_admission_deferred reason={} held_s={}",
                deferral.code(),
                held.as_secs()
            );
            // Every refusal that outlasts the whole budget is a finished, typed answer for this study, not a reason to
            // keep waiting until the campaign deadline. An attempt that never launched is charged nothing.
            if deferral == Deferral::DidNotSettle || held >= gate.max_wait() {
                self.thermal_terminal = Some(deferral.code());
            }
        } else {
            log::debug!(
                "thermal_admission_not_yet admission={admission:?} held_s={}",
                held.as_secs()
            );
        }
        false
    }

    pub fn new(port: P) -> Self {
        Self {
            port,
            current: None,
            settling: None,
            factors: Vec::new(),
            treatments: None,
            tool_dir: None,
            initializing: false,
            current_arm: None,
            warm_since: None,
            init_settle: init::INIT_SETTLE,
            hwmon_root: PathBuf::from("/sys/class/hwmon"),
            stop_hold: None,
            thermal_start: None,
            thermal_dispatch_read: std::sync::Arc::default(),
            suspend: Default::default(),
            instrumentation: None,
            capture: None,
            capture_bound: false,
            thermal_gate: None,
            thermal_held_since: None,
            thermal_terminal: None,
        }
    }
}

impl<P: SteamPort> SteamAttemptHost<P> {
    /// Binds the attempt's capture to the game process once it is sighted (Audit 37 section 3).
    fn bind_capture(&mut self) {
        let (Some(capture), Some(target)) = (self.capture.as_mut(), self.port.game_process())
        else {
            return;
        };
        if self.capture_bound {
            // Every look while the game runs asks which log it is writing, until one is seen.
            super::managed_capture::observe_writer(
                capture,
                std::path::Path::new("/proc"),
                target.pid.as_u32(),
                target.start_ticks,
            );
            return;
        }
        let Ok(boot) = crate::telemetry::identity::read_boot_id() else {
            return;
        };
        self.capture_bound = super::managed_capture::bind_process(
            capture,
            target.uid,
            &boot,
            target.pid.as_u32(),
            target.start_ticks,
        )
        .is_ok();
    }
}

impl<P: SteamPort> AttemptHost for SteamAttemptHost<P> {
    fn observe_idle_recheck(&mut self, recheck: Option<IdleRecheck>) {
        self.port.observe_idle_recheck(recheck);
    }

    fn observe_desktop_idle(&mut self, idle_at: Option<std::time::Instant>) {
        self.port.observe_desktop_idle(idle_at);
    }

    fn observe_user_input_idle(&mut self, input_idle_at: Option<std::time::Instant>) {
        self.port.observe_user_input_idle(input_idle_at);
    }

    fn observe_compositor_lost(&mut self, lost: bool) {
        self.port.observe_compositor_lost(lost);
    }

    fn health_blocked(&mut self) -> bool {
        self.port.health_blocked()
    }
    fn cpu_pressure_withheld(&mut self) -> bool {
        self.port.cpu_pressure_withheld()
    }

    fn safe_window(&mut self) -> bool {
        self.current.is_none() && self.port.safe_window() && self.thermal_admits()
    }

    fn thermal_terminal(&self) -> Option<&'static str> {
        self.thermal_terminal
    }

    fn take_thermal(&mut self) -> Option<super::thermal::ThermalContext> {
        let (early, early_limit) = self.thermal_start.take()?;
        // The dispatch check's own last sample, when there was one, is what the launch rested on.
        let (start, limit) = self
            .thermal_dispatch_read
            .lock()
            .ok()
            .and_then(|mut last| last.take())
            .unwrap_or((early, early_limit));
        Some(super::thermal::ThermalContext {
            start,
            limit,
            end: super::thermal::read(&self.hwmon_root),
        })
    }

    fn set_thermal_band(&mut self, band: Option<super::thermal::ThermalBand>) {
        self.thermal_held_since = None;
        self.thermal_terminal = None;
        // Every real workload gets the basic safe admission (readable sensors, away from the sensors' own limits, steady).
        // A frozen band, when the study has one, only narrows it; comparison calibration is not a precondition of safety.
        self.thermal_gate = Some(super::thermal_admission::ThermalGate::new(
            band,
            super::thermal_admission::SETTLE_BUDGET,
        ));
    }

    fn set_enabled_factors(&mut self, factors: &[super::ResearchFactor]) {
        self.factors = factors.to_vec();
    }

    fn set_instrumentation(
        &mut self,
        contract: Option<super::managed_capture::InstrumentationContractV1>,
    ) {
        self.instrumentation = contract;
    }

    fn check_prefixes(
        &mut self,
        arms: &[super::ProtonSource],
    ) -> Result<Option<super::prefix_identity::PrefixClass>, &'static str> {
        let mut inputs = Vec::new();
        for arm in arms {
            let slot = AttemptSlot {
                study_sha256: String::new(),
                context_sha256: String::new(),
                index: 0,
                arm: *arm,
                attempt: 0,
            };
            let tool = self
                .port
                .tool_dir(&slot)
                .map_err(|_| "PrefixToolUnavailable")?;
            inputs.push((self.port.study_compat_data().join(arm.dir_name()), tool));
        }
        super::prefix_identity::check(&inputs).map(Some)
    }

    fn arm_caches(&mut self, arms: &[super::ProtonSource]) -> &'static str {
        self.port
            .study_cache_root()
            .map_or("unknown", |root| super::arm_cache_state::state(&root, arms))
    }

    fn set_treatments(&mut self, treatments: Option<Vec<super::Treatment>>) {
        self.treatments = treatments;
    }

    fn attempt_index(&mut self) -> Option<u32> {
        self.current
    }

    fn attempt_treatment(&mut self) -> Option<super::Treatment> {
        let index = usize::try_from(self.current?).ok()?;
        self.treatments.as_ref()?.get(index).copied()
    }

    fn game_process(&mut self) -> Option<super::action_child::ChildTarget> {
        self.port.game_process()
    }
    fn runtime_witness(&mut self) -> Option<super::loaded_runtime::RuntimeWitness> {
        let runtime = self.port.loaded_runtime_now()?;
        Some(super::loaded_runtime::RuntimeWitness::of(
            runtime,
            self.tool_dir.as_deref(),
        ))
    }

    fn arm_spec(&mut self, slot: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        use super::driver_failure::{FailureClass, LaunchFailure};
        // (a within-source study applies its factor only to the attempts treated On)
        let (steamapps, proton_manifest) = self.port.library_paths();
        Ok(ArmSpec {
            tool_dir: self.port.tool_dir(slot).map_err(|_| LaunchFailure {
                class: FailureClass::Integrity,
                code: "ScheduledToolUnavailable",
            })?,
            // Every arm runs in its own private prefix below the study compatdata root.
            study_compat_data: self.port.study_compat_data().join(slot.arm.dir_name()),
            // Only the factors this study enabled (none for screening): a blocked or conflicting
            // factor refuses the arm rather than running it at baseline unannounced.
            arm_env: {
                let (factors, on) = self.factors_for(slot);
                let mut env = features::arm_env(slot.arm, &factors, on)
                    .map_err(|(f, b)| anyhow::anyhow!("feature {f:?} blocked: {b:?}"))?;
                // A declared managed capture instruments every arm alike, in the attempt's own directory.
                self.capture = None;
                if let Some(contract) = self.instrumentation {
                    let (capture, capture_env) = super::managed_capture::prepare(
                        &contract,
                        &self.port.study_compat_data(),
                        crate::syscall::geteuid(),
                    )?;
                    env.extend(capture_env);
                    self.capture = Some(capture);
                }
                env
            },
            steamapps,
            proton_manifest,
        })
    }

    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()> {
        use super::driver_failure::{FailureClass, LaunchFailure};
        LaunchFailure::require(
            self.current.is_none(),
            FailureClass::OwnershipUnresolved,
            "SettlementUnproven",
        )?;
        // The admission was some time ago: look once more at the moment of dispatch, before anything is claimed.
        if self.thermal_gate.is_some() && Self::junction_blocks(&self.hwmon_root) {
            return Err(LaunchFailure {
                class: FailureClass::Interrupted,
                code: super::thermal_admission::Deferral::NearCriticalLimit.code(),
            }
            .into());
        }
        if let Some(gate) = self.thermal_gate.as_ref()
            && let Some(deferral) = gate.recheck(
                super::thermal::read(&self.hwmon_root),
                super::thermal::read_limits(&self.hwmon_root),
            )
        {
            log::warn!(
                "thermal_dispatch_recheck_refused reason={}",
                deferral.code()
            );
            return Err(LaunchFailure {
                class: FailureClass::Interrupted,
                code: deferral.code(),
            }
            .into());
        }
        let tool_dir = self.port.tool_dir(slot).map_err(|_| LaunchFailure {
            class: FailureClass::Integrity,
            code: "ScheduledToolUnavailable",
        })?;
        self.current = Some(slot.index);
        self.current_arm = Some(slot.arm);
        self.capture_bound = false;
        self.initializing = context.intent.initialization;
        self.warm_since = None;
        self.tool_dir = Some(tool_dir);
        self.suspend.arm();
        if let Ok(mut last) = self.thermal_dispatch_read.lock() {
            *last = None;
        }
        self.thermal_start = Some((
            super::thermal::read(&self.hwmon_root),
            super::thermal::read_limits(&self.hwmon_root),
        ));
        let recheck: Option<DispatchRecheck> = self.thermal_gate.clone().map(|gate| {
            let root = self.hwmon_root.clone();
            let seen = std::sync::Arc::clone(&self.thermal_dispatch_read);
            Box::new(move || {
                if Self::junction_blocks(&root) {
                    return Some(super::thermal_admission::Deferral::NearCriticalLimit.code());
                }
                let (reading, limits) = (
                    super::thermal::read(&root),
                    super::thermal::read_limits(&root),
                );
                if let Ok(mut last) = seen.lock() {
                    *last = Some((reading, limits));
                }
                gate.recheck(reading, limits)
                    .map(super::thermal_admission::Deferral::code)
            }) as DispatchRecheck
        });
        self.port.set_dispatch_recheck(recheck);
        self.port.launch(slot, context)
    }

    fn poll(&mut self) -> Progress {
        let Some(index) = self.current else {
            return Progress::Failed {
                class: crate::autotune::research::driver::FailureClass::Integrity,
                code: "NoLaunchedAttempt".into(),
            };
        };
        if let Some(outcome) = self.settling.take() {
            return self.after_settlement(outcome);
        }
        // A sleep inside the attempt breaks what it measured, however its own monotonic clocks read.
        if self.suspend.slept() {
            return self.after_settlement(Progress::Failed {
                class: super::driver_failure::FailureClass::Interrupted,
                code: "SystemSuspendedDuringAttempt".into(),
            });
        }
        let state = self.port.state();
        let state = if self.initializing {
            match self.init_poll(index, state) {
                Ok(progress) => return progress,
                Err(other) => other,
            }
        } else {
            state
        };
        let outcome = match state {
            GameState::Running => {
                self.bind_capture();
                return Progress::Running;
            }
            GameState::Starting => return Progress::Running,
            GameState::Result { mut completion } => {
                // What the game had mapped is compared with the arm's own installation; a runtime
                // that was never observed stays unknown rather than matching.
                completion.runtime_binding = completion.loaded_runtime.as_ref().map(|runtime| {
                    self.tool_dir
                        .as_deref()
                        .map_or(super::loaded_runtime::RuntimeBinding::Unknown, |dir| {
                            runtime.bind_to(dir)
                        })
                });
                if completion.runtime_binding
                    == Some(super::loaded_runtime::RuntimeBinding::Mismatched)
                {
                    Progress::Failed {
                        class: super::driver::FailureClass::Integrity,
                        code: "RuntimeIdentityMismatch".into(),
                    }
                } else if let Err(code) = super::managed_capture::settle(
                    self.capture.take(),
                    self.capture_bound,
                    &mut completion,
                ) {
                    Progress::Failed {
                        class: super::driver::FailureClass::Integrity,
                        code: code.into(),
                    }
                } else if completion.managed_capture.is_none()
                    && completion.loaded_runtime.as_ref().is_some_and(|runtime| {
                        runtime.instrumentation_state()
                            == super::loaded_runtime::InstrumentationObservation::Observed
                    })
                {
                    // An instrumentation layer the arm never declared ran inside the game (Audit 36 section 8).
                    Progress::Failed {
                        class: super::driver::FailureClass::Integrity,
                        code: "UndeclaredInstrumentation".into(),
                    }
                } else {
                    Progress::Finished {
                        evidence: Box::new(AttemptEvidenceV1 {
                            identity: None,
                            thermal: self.take_thermal(),
                            long_session: None,
                            schema_version: 1,
                            slot_index: index,
                            average_fps: completion.metrics.average_fps,
                            native_completion: Some(completion),
                        }),
                    }
                }
            }
            GameState::InvalidNativeResult => {
                return Progress::Failed {
                    class: crate::autotune::research::driver::FailureClass::Integrity,
                    code: "InvalidNativeResult".into(),
                };
            }
            GameState::DesktopInterrupted => {
                return Progress::Failed {
                    class: crate::autotune::research::driver::FailureClass::Interrupted,
                    code: "DesktopInterrupted".into(),
                };
            }
            stopped @ (GameState::GpuReset | GameState::CompositorLost) => {
                return Progress::Failed {
                    class: crate::autotune::research::driver::FailureClass::Health,
                    code: match stopped {
                        GameState::GpuReset => "GpuReset".into(),
                        _ => "CompositorCrash".into(),
                    },
                };
            }
            GameState::ExitedWithoutResult => Progress::Failed {
                class: crate::autotune::research::driver::FailureClass::Incompatible,
                code: "ExitedWithoutNativeResult".into(),
            },
            GameState::IdentityMismatch => Progress::Failed {
                class: crate::autotune::research::driver::FailureClass::Integrity,
                code: "IdentityMismatch".into(),
            },
        };
        // The outcome is known, but nothing is reported until the launched tree is proven gone: the witness is
        // asked one step per poll, so a slow settlement never blocks the controller.
        self.after_settlement(outcome)
    }

    fn abort(&mut self) -> anyhow::Result<()> {
        self.port.stop()?;
        self.current = None;
        Ok(())
    }

    fn tool_file_sha256(&mut self, relative: &str) -> Option<String> {
        // A tool-relative path only: nothing that climbs out of the tool directory is read.
        if relative.starts_with('/') || relative.split('/').any(|part| part == "..") {
            return None;
        }
        let path = self.tool_dir.as_ref()?.join(relative);
        let meta = std::fs::metadata(&path).ok()?;
        (meta.is_file() && meta.len() <= 64 * 1024 * 1024)
            .then(|| std::fs::read(&path).ok())
            .flatten()
            .map(|bytes| stutter_core::hash::sha256_hex(&bytes))
    }

    fn set_stop_hold(&mut self, gate: SharedActionGate) {
        self.stop_hold = Some(gate);
    }

    fn abort_step(&mut self) -> StopStep {
        let step = self.held_stop_step();
        if step == StopStep::Settled {
            self.current = None;
        }
        step
    }
}

#[cfg(test)]
#[path = "steam_host_tests.rs"]
mod tests;
