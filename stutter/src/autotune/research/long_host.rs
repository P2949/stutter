//! The CP-LONG attempt host (PLAN section 7): an `AttemptHost` that launches a long attempt through the
//! ordinary host (same admission, tickets and settlement), plays the authorized work unit through a
//! `LongSessionDriver`, and finishes with a sealed session record instead of a native benchmark result.
//! Every other attempt is delegated untouched. The record is accepted only through
//! `long_receipt::verify`, which does not trust the driver's own claims, and the process tree is settled
//! through the inner host before the attempt can finish. With the build's `UnavailableDriver` a long
//! attempt fails with the typed `BlockedNoLongSessionDriver`; nothing is ever run on the benchmark.

use super::{
    AttemptSlot, ProtonSource, ResearchFactor, Treatment,
    action_child::ChildTarget,
    dispatch_context::{ArmSpec, DispatchContextV1},
    driver::{AttemptHost, FailureClass, Progress},
    driver_failure::LaunchFailure,
    long_receipt::{LongProgress, LongSessionDriver, LongSessionRecord, SessionProcess, verify},
    long_session::LongWorkUnit,
    report::AttemptEvidenceV1,
    scene_witness::{SceneObservation, SceneProvider, SceneReceipt},
    steam_host::StopStep,
    user_launcher::is_long_study,
};

pub struct LongAttemptHost<H: AttemptHost, D: LongSessionDriver> {
    inner: H,
    driver: D,
    /// The long attempt in flight: its unit and the window it was authorized for.
    session: Option<(LongWorkUnit, u32)>,
    /// An outcome decided on an earlier poll whose game tree is still being stopped, one bounded step per poll.
    settling: Option<Outcome>,
    /// What witnesses the scene the unit froze, and what it has seen of this session so far.
    scene: Option<Box<dyn SceneProvider>>,
    scene_seen: Vec<SceneObservation>,
    /// The scene was lost, drifted, went silent or overflowed in this session: nothing is admitted again until the next launch.
    scene_failure: Option<&'static str>,
    /// One monotonic clock shared by the scene witness and route driver.
    monotonic_ms: Box<dyn FnMut() -> Option<u64> + Send>,
    began: Option<u64>,
    /// The display the session must still be on when it ends.
    display_at_launch: Option<String>,
}

/// What the attempt reports once its game is proven gone.
enum Outcome {
    Fail(FailureClass, String),
    Done {
        record: Box<LongSessionRecord>,
        unit: Box<LongWorkUnit>,
        window: u32,
        index: u32,
        thermal: Option<Box<super::thermal::ThermalContext>>,
    },
}

impl<H: AttemptHost, D: LongSessionDriver> LongAttemptHost<H, D> {
    pub fn new(inner: H, driver: D) -> Self {
        Self {
            inner,
            driver,
            session: None,
            settling: None,
            scene: None,
            scene_seen: Vec::new(),
            scene_failure: None,
            monotonic_ms: Box::new(|| {
                crate::syscall::clock_gettime_ns(libc::CLOCK_MONOTONIC)
                    .ok()
                    .map(|ns| ns / 1_000_000)
            }),
            began: None,
            display_at_launch: None,
        }
    }

    /// The provider that witnesses the scene a unit freezes; without one such a unit is refused at launch.
    pub fn with_scene(mut self, provider: Box<dyn SceneProvider>) -> Self {
        self.scene = Some(provider);
        self
    }

    #[cfg(test)]
    pub(super) fn with_monotonic_clock(
        mut self,
        clock: Box<dyn FnMut() -> Option<u64> + Send>,
    ) -> Self {
        self.monotonic_ms = clock;
        self
    }

    fn elapsed_ms(&mut self) -> Option<u64> {
        let origin = self.began?;
        (self.monotonic_ms)()?.checked_sub(origin)
    }

    /// One look at the scene while the session runs: what the provider sees is kept raw, and a loss, a change of scene or
    /// a scene that never loaded in time stops the session instead of letting it be measured.
    fn watch_scene(
        &mut self,
        unit: &LongWorkUnit,
        process: Option<SessionProcess>,
        now_ms: u64,
    ) -> Option<&'static str> {
        let contract = unit.scene.as_ref()?;
        let Some(provider) = self.scene.as_mut() else {
            return Some("LongSceneNeverWitnessed");
        };
        let Some(process) = process else {
            if !self.scene_seen.is_empty() {
                return Some("LongSceneWrongTarget");
            }
            return (now_ms > u64::from(contract.load_deadline_seconds) * 1_000)
                .then_some("LongSceneLoadTimeout");
        };
        let room = super::scene_witness::MAX_OBSERVATIONS.saturating_sub(self.scene_seen.len());
        let seen = provider.observe(process, now_ms);
        if seen.len() > room {
            return Some("LongSceneObservationsOverflow");
        }
        self.scene_seen.extend(seen);
        super::scene_witness::validate_prefix(contract, &self.scene_seen, process, now_ms).err()
    }

    /// An attempt of a child study on the long profile: it carries the authorized unit and runs under
    /// exactly the long window.
    fn long_of(context: &DispatchContextV1) -> Option<(LongWorkUnit, u32)> {
        let intent = &context.intent;
        is_long_study(intent)
            .then(|| {
                intent
                    .long_work_unit
                    .clone()
                    .map(|unit| (unit, intent.max_attempt_seconds))
            })
            .flatten()
    }

    /// Stop the session driver once, then the game tree one bounded step per poll: a slow settlement never blocks the
    /// controller, and the outcome is reported only once the tree is proven gone.
    fn begin_settling(&mut self, outcome: Outcome) -> Progress {
        self.session = None;
        if self.driver.abort().is_err() {
            return Self::unverified();
        }
        self.settle_step(outcome)
    }

    fn settle_step(&mut self, outcome: Outcome) -> Progress {
        match self.inner.abort_step() {
            StopStep::Pending => {
                self.settling = Some(outcome);
                Progress::Running
            }
            StopStep::Unsettled => Self::unverified(),
            StopStep::Settled => {
                // Settled only once the session's own teardown is proven too.
                if self.driver.retire().is_err() {
                    return Self::unverified();
                }
                self.settled_outcome(outcome)
            }
        }
    }

    fn settled_outcome(&mut self, outcome: Outcome) -> Progress {
        match outcome {
            Outcome::Fail(class, code) => Progress::Failed { class, code },
            Outcome::Done {
                record,
                unit,
                window,
                index,
                thermal,
            } => {
                // Only a proven settlement lets the host attest the record as settled before it is verified.
                let mut record = record;
                record.settled = true;
                record.display_sha256 = self.inner.display_sha256();
                if record.display_sha256 != self.display_at_launch {
                    return Progress::Failed {
                        class: FailureClass::Interrupted,
                        code: "DisplayChanged".into(),
                    };
                }
                let Some(settled_at_ms) = self.elapsed_ms() else {
                    return Progress::Failed {
                        class: FailureClass::Integrity,
                        code: "LongSessionClockUnavailable".into(),
                    };
                };
                record.settled_at_ms = Some(settled_at_ms);
                if let Err(code) = verify(&record, &unit, window) {
                    return Progress::Failed {
                        class: FailureClass::Integrity,
                        code: code.into(),
                    };
                }
                Progress::Finished {
                    evidence: Box::new(AttemptEvidenceV1 {
                        identity: None,
                        thermal: thermal.map(|context| *context),
                        schema_version: 1,
                        slot_index: index,
                        // No FPS exists: the record is the evidence, this only has to be a valid placeholder.
                        average_fps: 1.0,
                        native_completion: None,
                        long_session: Some(record),
                    }),
                }
            }
        }
    }

    fn unverified() -> Progress {
        Progress::Failed {
            class: FailureClass::OwnershipUnresolved,
            code: "SettlementUnverified".into(),
        }
    }
}

impl<H: AttemptHost, D: LongSessionDriver> AttemptHost for LongAttemptHost<H, D> {
    fn observe_idle_recheck(&mut self, recheck: Option<super::driver::IdleRecheck>) {
        self.inner.observe_idle_recheck(recheck);
    }
    fn observe_desktop_idle(&mut self, idle_at: Option<std::time::Instant>) {
        self.inner.observe_desktop_idle(idle_at);
    }
    fn observe_user_input_idle(&mut self, input_idle_at: Option<std::time::Instant>) {
        self.inner.observe_user_input_idle(input_idle_at);
    }
    fn observe_compositor_lost(&mut self, lost: bool) {
        self.inner.observe_compositor_lost(lost);
    }
    fn health_blocked(&mut self) -> bool {
        self.inner.health_blocked()
    }
    fn cpu_pressure_withheld(&mut self) -> bool {
        self.inner.cpu_pressure_withheld()
    }
    fn set_enabled_factors(&mut self, factors: &[ResearchFactor]) {
        self.inner.set_enabled_factors(factors);
    }
    fn set_instrumentation(
        &mut self,
        contract: Option<super::managed_capture::InstrumentationContractV1>,
    ) {
        self.inner.set_instrumentation(contract);
    }
    fn set_thermal_band(&mut self, band: Option<super::thermal::ThermalBand>) {
        self.inner.set_thermal_band(band);
    }
    fn thermal_terminal(&self) -> Option<&'static str> {
        self.inner.thermal_terminal()
    }
    fn take_thermal(&mut self) -> Option<super::thermal::ThermalContext> {
        self.inner.take_thermal()
    }
    fn set_treatments(&mut self, treatments: Option<Vec<Treatment>>) {
        self.inner.set_treatments(treatments);
    }
    fn attempt_index(&mut self) -> Option<u32> {
        self.inner.attempt_index()
    }
    fn attempt_treatment(&mut self) -> Option<Treatment> {
        self.inner.attempt_treatment()
    }
    fn check_prefixes(
        &mut self,
        arms: &[ProtonSource],
    ) -> Result<Option<super::prefix_identity::PrefixClass>, &'static str> {
        self.inner.check_prefixes(arms)
    }
    fn game_process(&mut self) -> Option<ChildTarget> {
        self.inner.game_process()
    }
    fn scene_admits(&mut self) -> bool {
        if self.scene_failure.is_some() || self.settling.is_some() {
            return false;
        }
        let Some(contract) = self
            .session
            .as_ref()
            .and_then(|(unit, _)| unit.scene.clone())
        else {
            return self.inner.scene_admits();
        };
        let Some(now_ms) = self.elapsed_ms() else {
            self.scene_failure = Some("LongSessionClockUnavailable");
            return false;
        };
        let Some(target) = self.inner.game_process() else {
            if !self.scene_seen.is_empty() {
                self.scene_failure = Some("LongSceneWrongTarget");
            }
            return false;
        };
        let process = SessionProcess {
            pid: target.pid,
            start_ticks: target.start_ticks,
            uid: target.uid,
        };
        match super::scene_witness::validate_prefix(&contract, &self.scene_seen, process, now_ms) {
            Ok(Some(_)) => self.inner.scene_admits(),
            Ok(None) => false,
            Err(code) => {
                self.scene_failure = Some(code);
                false
            }
        }
    }
    fn safe_window(&mut self) -> bool {
        self.inner.safe_window()
    }
    fn arm_spec(&mut self, slot: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        self.inner.arm_spec(slot)
    }

    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()> {
        let long = Self::long_of(context);
        if is_long_study(&context.intent) && long.is_none() {
            return Err(LaunchFailure {
                class: FailureClass::Environment,
                code: "BlockedNoComparableLongWorkUnit",
            }
            .into());
        }
        // A session that could never be played is refused before Steam is asked for the game.
        if let Some((unit, _)) = &long {
            // A scene the unit freezes needs a witness of that kind before anything is launched.
            if unit.scene.as_ref().is_some_and(|contract| {
                self.scene.as_ref().map(|provider| provider.kind())
                    != Some(contract.provider.as_str())
            }) {
                return Err(LaunchFailure {
                    class: FailureClass::Environment,
                    code: "BlockedNoComparableLongWorkUnit",
                }
                .into());
            }
            self.driver.check(unit).map_err(|code| LaunchFailure {
                class: FailureClass::Environment,
                code,
            })?;
            self.driver
                .bind_attempt(slot, unit)
                .map_err(|code| LaunchFailure {
                    class: FailureClass::Environment,
                    code,
                })?;
            // Whatever the game is launched into must be up before it is.
            self.driver.prepare().map_err(|code| LaunchFailure {
                class: FailureClass::Environment,
                code,
            })?;
        }
        let attempt_origin = if long.is_some() {
            Some((self.monotonic_ms)().ok_or(LaunchFailure {
                class: FailureClass::Environment,
                code: "LongSessionClockUnavailable",
            })?)
        } else {
            None
        };
        let frozen = context.intent.display_sha256.clone();
        self.display_at_launch = frozen.or_else(|| self.inner.display_sha256());
        self.inner.launch(slot, context)?;
        self.scene_seen.clear();
        self.scene_failure = None;
        self.began = attempt_origin;
        if let Some((unit, window)) = long {
            if let Err(code) = self.driver.start(&unit) {
                // The game was launched. The refusal is reported at once and the driver's failure path stops the game
                // through `abort_step`, one bounded step per tick, so a slow settlement never blocks this call.
                let _ = self.driver.abort();
                return Err(LaunchFailure {
                    class: FailureClass::Environment,
                    code,
                }
                .into());
            }
            self.session = Some((unit, window));
        }
        Ok(())
    }

    fn poll(&mut self) -> Progress {
        if let Some(outcome) = self.settling.take() {
            return self.settle_step(outcome);
        }
        let Some((unit, window)) = self.session.clone() else {
            return self.inner.poll();
        };
        // The inner host still watches the game (a GPU reset, an interrupted desktop, an exit); its
        // failures win. No native benchmark result is expected, so it never finishes a long attempt.
        if let Progress::Failed { class, code } = self.inner.poll() {
            self.session = None;
            let _ = self.driver.abort();
            return Progress::Failed { class, code };
        }
        let sighted = self.inner.game_process().map(|target| SessionProcess {
            pid: target.pid,
            start_ticks: target.start_ticks,
            uid: target.uid,
        });
        let Some(attempt_elapsed_ms) = self.elapsed_ms() else {
            return self.begin_settling(Outcome::Fail(
                FailureClass::Integrity,
                "LongSessionClockUnavailable".into(),
            ));
        };
        self.driver
            .observe_attempt_elapsed_ms(Some(attempt_elapsed_ms));
        if let Some(code) = self
            .scene_failure
            .or_else(|| self.watch_scene(&unit, sighted, attempt_elapsed_ms))
        {
            self.scene_failure = Some(code);
            let class = match code {
                "LongSceneWrongTarget"
                | "LongSceneObservationsReordered"
                | "LongSceneObservationOutsideSession"
                | "LongSceneObservationsOverflow" => FailureClass::Integrity,
                _ => FailureClass::Incompatible,
            };
            return self.begin_settling(Outcome::Fail(class, code.into()));
        }
        // A scene-bound route is gameplay measurement, not loading/setup. Do not let the route driver
        // start its duration or send input until the provider has confirmed this exact scene for this
        // exact process. Both clocks still use the same pre-launch attempt origin, so the receipt can
        // retain the setup/loading interval without counting it as route exposure.
        let route_process = if let Some(contract) = unit.scene.as_ref() {
            let loaded = match sighted {
                Some(process) => super::scene_witness::validate_prefix(
                    contract,
                    &self.scene_seen,
                    process,
                    attempt_elapsed_ms,
                )
                .map(|witness| witness.is_some()),
                None => Ok(false),
            };
            match loaded {
                Ok(true) => sighted,
                Ok(false) => None,
                Err(code) => {
                    self.scene_failure = Some(code);
                    return self
                        .begin_settling(Outcome::Fail(FailureClass::Integrity, code.into()));
                }
            }
        } else {
            sighted
        };
        self.driver.observe_process(route_process);
        match self.driver.poll() {
            LongProgress::Running => Progress::Running,
            LongProgress::Failed(code) => {
                self.begin_settling(Outcome::Fail(FailureClass::Incompatible, code.into()))
            }
            LongProgress::Completed(mut record) => {
                if let Some(contract) = unit.scene.as_ref() {
                    record.scene = Some(SceneReceipt {
                        provider: contract.provider.clone(),
                        contract_sha256: contract.sha256(),
                        observations: std::mem::take(&mut self.scene_seen),
                    });
                }
                // Read what the game has mapped while it still runs; another build's files are refused at once.
                record.runtime = self.inner.runtime_witness();
                if record.runtime.as_ref().is_some_and(|witness| {
                    witness.binding == super::loaded_runtime::RuntimeBinding::Mismatched
                }) {
                    return self.begin_settling(Outcome::Fail(
                        FailureClass::Integrity,
                        "RuntimeIdentityMismatch".into(),
                    ));
                }
                let Some(index) = self.inner.attempt_index() else {
                    return self.begin_settling(Outcome::Fail(
                        FailureClass::Integrity,
                        "NoLaunchedAttempt".into(),
                    ));
                };
                // A driver cannot know the game is gone: the host stops both halves before it attests the record.
                // Read while the game still runs, as a short attempt's end is.
                let thermal = self.inner.take_thermal().map(Box::new);
                self.begin_settling(Outcome::Done {
                    record,
                    unit: Box::new(unit),
                    window,
                    index,
                    thermal,
                })
            }
        }
    }

    fn abort(&mut self) -> anyhow::Result<()> {
        self.session = None;
        let session = self.driver.abort();
        let process = self.inner.abort();
        // The session is taken down only once the game is gone: it is the game's display.
        let retired = if process.is_ok() {
            self.driver.retire().map_err(|code| anyhow::anyhow!(code))
        } else {
            Ok(())
        };
        session.and(process).and(retired)
    }

    fn tool_file_sha256(&mut self, relative: &str) -> Option<String> {
        self.inner.tool_file_sha256(relative)
    }

    fn set_stop_hold(&mut self, gate: super::action_gate::SharedActionGate) {
        self.inner.set_stop_hold(gate);
    }

    fn abort_step(&mut self) -> super::steam_host::StopStep {
        self.session = None;
        let session = self.driver.abort();
        let process = self.inner.abort_step();
        let retired =
            process != super::steam_host::StopStep::Settled || self.driver.retire().is_ok();
        if session.is_err() || !retired {
            return super::steam_host::StopStep::Unsettled;
        }
        process
    }
}

#[cfg(test)]
#[path = "long_host_tests.rs"]
mod tests;
