//! The production `LongSessionDriver` (PLAN section 7): it plays a route plan phase by phase through a
//! `RouteInput`, on the clock, while watching the host-attested game process, and produces the session
//! record from what actually happened (real phase boundaries, the real process identity). It never claims
//! the game is settled: `LongAttemptHost` stops the game and attests that before verifying the record.
//!
//! Everything but the input backend is real and tested here. The one thing this repository cannot supply
//! is the backend that actually sends the route's inputs to the game, so the build's input is
//! `UnavailableInput`: starting a session then fails with the typed `BlockedNoLongSessionDriver`, exactly as
//! the plain `UnavailableDriver` does, and a physical backend is the only thing left to add.

use super::{
    long_receipt::{LongProgress, LongSessionDriver, LongSessionRecord, Phase, SessionProcess},
    long_session::LongWorkUnit,
};

/// One phase of the route: what the player is doing and for how long.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RouteStep {
    pub phase: String,
    pub seconds: u32,
}

/// Sends a route's inputs to the game. The physical implementation does not exist in this repository.
pub trait RouteInput: Send {
    fn bind_attempt(
        &mut self,
        _binding: self::session_provider::AttemptBinding,
    ) -> Result<(), &'static str> {
        Ok(())
    }
    /// Whether this backend can actually drive the game.
    fn available(&self) -> bool;
    /// Whether everything that can be checked before a game exists is in place, or which part is not. What depends on the
    /// game is checked when it is bound.
    fn ready(&self) -> Result<(), &'static str> {
        if self.available() {
            Ok(())
        } else {
            Err("BlockedNoLongSessionDriver")
        }
    }
    /// The route enters a phase: start sending that phase's inputs.
    /// The digest of the helper that delivers the inputs, when there is one: the session is not the same session played by
    /// another program, so it is part of the definition a unit must carry.
    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(None)
    }
    /// Where the session is delivered and what delivers it, bound into the definition so that the same route played through
    /// another socket, program or seat is not the unit's session. `None` for an input with no destination of its own.
    fn destination_sha256(&self) -> Option<String> {
        None
    }
    /// Digest of the isolated session's owned process plan and focus probe, when configured.
    fn session_setup_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(None)
    }
    fn begin_phase(&mut self, phase: &str) -> Result<(), &'static str>;
    /// Time has passed inside the current phase: send whatever that phase scheduled by now.
    fn tick(&mut self, _elapsed_ms: u64) -> Result<(), &'static str> {
        Ok(())
    }
    /// Whether every step the current phase scheduled has been sent. A phase is not credited with inputs still owed.
    fn phase_delivered(&self) -> bool {
        true
    }
    /// Where the inputs went and how many were acknowledged, for the session's record. `Err` fails the session.
    fn receipt(&self) -> Result<Option<super::long_receipt::InputReceipt>, &'static str> {
        Ok(None)
    }
    /// Bring up the session the game is to be launched into, before the launch.
    fn prepare(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    /// The game is proven gone: take the session down, and say whether it is proven down.
    fn retire(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    /// The route is over or abandoned: stop sending anything.
    fn stop(&mut self);
    /// The game process the host attested for this session: an input that must prove where it sends (the seat the game
    /// runs on) does so here, before the route's first phase, and a refusal fails the session. Most inputs have nothing to do.
    fn bind(&mut self, _process: SessionProcess) -> Result<(), &'static str> {
        Ok(())
    }
    /// SHA-256 (hex) of the key script this input plays, so the route and the inputs it sends are one frozen
    /// definition; empty for an input with no script of its own.
    fn script_sha256(&self) -> String {
        String::new()
    }
    /// Whether, after `stop`, every input this backend sent is known to have been released. A backend whose
    /// release writes can fail must say so; a session then fails rather than passing as clean.
    fn released(&self) -> bool {
        true
    }
}

/// The build's input: it cannot drive the game, and says so.
pub struct UnavailableInput;

impl RouteInput for UnavailableInput {
    fn available(&self) -> bool {
        false
    }
    fn begin_phase(&mut self, _phase: &str) -> Result<(), &'static str> {
        Err("BlockedNoLongSessionDriver")
    }
    fn stop(&mut self) {}
}

/// The longest the controller may go between two polls while the route is playing. A longer silence means
/// inputs scheduled in it were not delivered when planned, so the session fails instead of crediting phases.
pub(super) const MAX_POLL_GAP_SECONDS: u64 = 2;

/// The definition digest of a route and its script.
pub fn definition_sha256_of(route: &[RouteStep], script_sha256: &str) -> String {
    let mut text = String::from("stutter-long-route-v1\n");
    for step in route {
        text.push_str(&format!("{}:{}\n", step.phase, step.seconds));
    }
    text.push_str("script:");
    text.push_str(script_sha256);
    stutter_core::hash::sha256_hex(text.as_bytes())
}

/// Digest of the ordered phase names and durations, independent of the key script and private resources.
pub fn schedule_sha256_of(route: &[RouteStep]) -> String {
    let mut text = String::from("stutter-long-schedule-v1\n");
    for step in route {
        text.push_str(&format!("{}:{}\n", step.phase, step.seconds));
    }
    stutter_core::hash::sha256_hex(text.as_bytes())
}

struct Running {
    unit_id: String,
    definition_sha256: String,
    started: Option<u64>,
    process: Option<SessionProcess>,
    cursor: usize,
    phase_started: u64,
    last_poll: u64,
    max_gap: u64,
    /// Fallback route-local origin and current phase's launch-attempt elapsed time.
    origin_ms: u64,
    last_poll_ms: u64,
    phase_begun_ms: u64,
    phases: Vec<Phase>,
    /// The acknowledged count at each phase's close, when the input keeps one.
    phase_acknowledged: Vec<u32>,
}

pub struct RouteDriver<I: RouteInput> {
    input: I,
    route: Vec<RouteStep>,
    /// The save directory the session starts from, hashed anew at every start: the definition names the save as it is.
    save_dir: Option<std::path::PathBuf>,
    clock: Box<dyn FnMut() -> u64 + Send>,
    /// A monotonic millisecond clock for what is observed of each phase.
    millis: Box<dyn FnMut() -> u64 + Send>,
    observed: Option<SessionProcess>,
    /// Attempt-relative monotonic elapsed supplied by LongAttemptHost, the same origin scene evidence uses.
    attempt_elapsed_ms: Option<u64>,
    state: Option<Running>,
}

impl<I: RouteInput> RouteDriver<I> {
    /// The digest the work unit must carry for this route and these inputs: phase names and lengths in order,
    /// then the input's own script. A unit that names another definition is not this route.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the operator's authorization of a long work unit asks the driver for the definition it must carry"
        )
    )]
    pub fn definition_sha256(&self) -> String {
        self.definition().unwrap_or_default()
    }

    /// As `definition_sha256`, with the save the session starts from bound in when the driver has one (an unreadable save
    /// has no definition).
    pub(crate) fn definition(&self) -> Result<String, &'static str> {
        let route = definition_sha256_of(&self.route, &self.input.script_sha256());
        let base = match &self.save_dir {
            None => route,
            Some(dir) => save_identity::session_definition_sha256(
                &self.route,
                &self.input.script_sha256(),
                &save_identity::save_identity_sha256(dir)?,
            ),
        };
        let bound = match self.input.helper_sha256()? {
            None => base,
            Some(helper) => stutter_core::hash::sha256_hex(
                format!("stutter-long-helper-v1\nbase:{base}\nhelper:{helper}\n").as_bytes(),
            ),
        };
        let bound = match self.input.session_setup_sha256()? {
            None => bound,
            Some(setup) => stutter_core::hash::sha256_hex(
                format!("stutter-long-session-setup-v1\nbase:{bound}\nsetup:{setup}\n").as_bytes(),
            ),
        };
        Ok(match self.input.destination_sha256() {
            None => bound,
            Some(destination) => stutter_core::hash::sha256_hex(
                format!("stutter-long-destination-v1\nbase:{bound}\ndest:{destination}\n")
                    .as_bytes(),
            ),
        })
    }

    /// The session starts from this save directory, and its identity is part of the definition a unit must carry.
    pub fn with_save_dir(mut self, dir: std::path::PathBuf) -> Self {
        self.save_dir = Some(dir);
        self
    }

    pub fn new(input: I, route: Vec<RouteStep>, clock: Box<dyn FnMut() -> u64 + Send>) -> Self {
        Self {
            input,
            route,
            save_dir: None,
            clock,
            millis: {
                let origin = std::time::Instant::now();
                Box::new(move || u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX))
            },
            observed: None,
            attempt_elapsed_ms: None,
            state: None,
        }
    }

    /// Replace the millisecond clock, to step it with the session clock.
    #[cfg(test)]
    pub(crate) fn with_millis(mut self, millis: Box<dyn FnMut() -> u64 + Send>) -> Self {
        self.millis = millis;
        self
    }

    /// The route's length in seconds: the duration a work unit for it must carry.
    pub(crate) fn total_seconds(&self) -> u64 {
        self.route.iter().map(|step| u64::from(step.seconds)).sum()
    }

    /// The route's phases in order, for the operator who authorizes a unit for it.
    pub(crate) fn phases(&self) -> &[RouteStep] {
        &self.route
    }

    pub(crate) fn schedule_sha256(&self) -> String {
        schedule_sha256_of(&self.route)
    }

    pub(crate) fn script_sha256(&self) -> String {
        self.input.script_sha256()
    }

    pub(crate) fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        self.input.helper_sha256()
    }

    pub(crate) fn destination_sha256(&self) -> Option<String> {
        self.input.destination_sha256()
    }

    fn fail(&mut self, code: &'static str) -> LongProgress {
        self.input.stop();
        self.state = None;
        LongProgress::Failed(if self.input.released() {
            code
        } else {
            "LongInputReleaseUnverified"
        })
    }
}

impl<I: RouteInput> LongSessionDriver for RouteDriver<I> {
    fn bind_attempt(
        &mut self,
        slot: &super::journal::AttemptSlot,
        unit: &super::long_session::LongWorkUnit,
    ) -> Result<(), &'static str> {
        let binding = self::session_provider::AttemptBinding {
            study_sha256: slot.study_sha256.clone(),
            context_sha256: slot.context_sha256.clone(),
            slot_index: slot.index,
            attempt: slot.attempt,
            work_unit_id: unit.id.clone(),
            work_unit_definition_sha256: unit.definition_sha256.clone(),
            session_id: String::new(),
        };
        self.input.bind_attempt(binding)
    }
    fn prepare(&mut self) -> Result<(), &'static str> {
        self.input.prepare()
    }

    fn retire(&mut self) -> Result<(), &'static str> {
        self.input.retire()
    }

    fn observe_process(&mut self, process: Option<SessionProcess>) {
        self.observed = process;
    }

    fn observe_attempt_elapsed_ms(&mut self, elapsed_ms: Option<u64>) {
        self.attempt_elapsed_ms = elapsed_ms;
    }

    fn check(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        self.input.ready()?;
        // The unit names a definition; this is only that session if route and inputs hash to it.
        let definition = self.definition().map_err(|_| "BlockedSaveUnreadable")?;
        if unit.definition_sha256 != definition {
            return Err("BlockedRouteDoesNotMatchTheUnit");
        }
        if unit.helper_sha256 != self.input.helper_sha256()?
            || unit.destination_sha256 != self.input.destination_sha256()
        {
            return Err("BlockedRouteDoesNotMatchTheUnit");
        }
        if unit.route_sha256 != schedule_sha256_of(&self.route)
            || unit.script_sha256 != self.input.script_sha256()
        {
            return Err("BlockedRouteDoesNotMatchTheUnit");
        }
        // The route must be exactly the unit's authorized length, never a shorter one passed off as it.
        if self.route.is_empty() || self.total_seconds() != u64::from(unit.duration_seconds) {
            return Err("BlockedRouteDoesNotMatchTheUnit");
        }
        Ok(())
    }

    fn start(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        // Asked again: the save the definition names may have changed since the pre-launch check.
        self.check(unit)?;
        self.attempt_elapsed_ms = None;
        self.state = Some(Running {
            unit_id: unit.id.clone(),
            definition_sha256: unit.definition_sha256.clone(),
            started: None,
            process: None,
            cursor: 0,
            phase_started: 0,
            last_poll: 0,
            max_gap: 0,
            origin_ms: 0,
            last_poll_ms: 0,
            phase_begun_ms: 0,
            phases: Vec::new(),
            phase_acknowledged: Vec::new(),
        });
        Ok(())
    }

    fn poll(&mut self) -> LongProgress {
        let now = (self.clock)();
        // One millisecond reading stands for the whole poll.
        let now_ms = (self.millis)();
        let total_ms = self.total_seconds() * 1_000;
        let observed = self.observed;
        let Some(state) = self.state.as_mut() else {
            return LongProgress::Failed("LongSessionNotStarted");
        };
        // The route begins once the host has attested the game process, and the game must stay that
        // very process (pid and start time) for the whole session.
        match (state.process, observed) {
            (None, None) => return LongProgress::Running,
            (None, Some(process)) => {
                state.process = Some(process);
                state.started = Some(now);
                state.phase_started = now;
                state.last_poll = now;
                let first = self.route[0].phase.clone();
                // The input proves where it sends before anything is sent.
                if let Err(code) = self.input.bind(process) {
                    return self.fail(code);
                }
                state.origin_ms = now_ms;
                state.last_poll_ms = now_ms;
                state.phase_begun_ms = self.attempt_elapsed_ms.unwrap_or(0);
                if let Err(code) = self.input.begin_phase(&first) {
                    return self.fail(code);
                }
                return LongProgress::Running;
            }
            (Some(was), Some(is)) if was == is => {}
            _ => return self.fail("LongSessionProcessLost"),
        }
        if now < state.last_poll {
            return self.fail("LongSessionClockWentBack");
        }
        // Whole seconds alone would let a gap of almost a second more through.
        if now.saturating_sub(state.last_poll) > MAX_POLL_GAP_SECONDS
            || now_ms.saturating_sub(state.last_poll_ms) > MAX_POLL_GAP_SECONDS * 1_000
        {
            return self.fail("LongSessionInputGap");
        }
        state.max_gap = state.max_gap.max(now.saturating_sub(state.last_poll));
        state.last_poll = now;
        state.last_poll_ms = now_ms;
        // Close every phase whose time has come (a late poll closes several, at their true boundaries).
        loop {
            let step = &self.route[state.cursor];
            let end = state.phase_started + u64::from(step.seconds);
            // The whole-second clock may have started late in its second, and the scene check counts
            // milliseconds: the last phase stays open until the route has also run its length in them.
            let measured_from = state
                .phases
                .first()
                .map_or(state.phase_begun_ms, |phase| phase.observed_ms[0]);
            let elapsed_ms = self
                .attempt_elapsed_ms
                .unwrap_or_else(|| now_ms.saturating_sub(state.origin_ms));
            let short = state.cursor + 1 == self.route.len()
                && elapsed_ms.saturating_sub(measured_from) < total_ms;
            if now < end || short {
                // Held within the current whole second: never behind the session clock, and never past
                // it, so the closing tick below cannot step back.
                let whole_ms = (now - state.phase_started) * 1000;
                // Past the phase's end only the closing tick's own time may be sent.
                let latest_ms = whole_ms + if now < end { 999 } else { 0 };
                let started = state.started.unwrap_or(state.phase_started);
                let since_phase_ms = now_ms
                    .saturating_sub(state.origin_ms)
                    .saturating_sub((state.phase_started - started) * 1000)
                    .clamp(whole_ms, latest_ms);
                if let Err(code) = self.input.tick(since_phase_ms) {
                    return self.fail(code);
                }
                return LongProgress::Running;
            }
            // Deliver every step still due in the phase before it closes; one too late to deliver fails the session.
            if let Err(code) = self.input.tick((now - state.phase_started) * 1000) {
                return self.fail(code);
            }
            if !self.input.phase_delivered() {
                return self.fail("LongInputIncomplete");
            }
            state.phases.push(Phase {
                name: step.phase.clone(),
                started_unix: state.phase_started,
                ended_unix: end,
                observed_ms: [
                    state.phase_begun_ms,
                    self.attempt_elapsed_ms
                        .unwrap_or_else(|| now_ms.saturating_sub(state.origin_ms)),
                ],
            });
            match self.input.receipt() {
                Ok(receipt) => state
                    .phase_acknowledged
                    .extend(receipt.map(|receipt| receipt.acknowledged)),
                Err(code) => return self.fail(code),
            }
            state.phase_started = end;
            state.cursor += 1;
            if state.cursor == self.route.len() {
                break;
            }
            let next = self.route[state.cursor].phase.clone();
            state.phase_begun_ms = self
                .attempt_elapsed_ms
                .unwrap_or_else(|| now_ms.saturating_sub(state.origin_ms));
            if let Err(code) = self.input.begin_phase(&next) {
                return self.fail(code);
            }
        }
        let settlement_started_ms = self
            .attempt_elapsed_ms
            .unwrap_or_else(|| now_ms.saturating_sub(state.origin_ms));
        self.input.stop();
        if !self.input.released() {
            return self.fail("LongInputReleaseUnverified");
        }
        let (Some(started), Some(process)) = (state.started, state.process) else {
            return self.fail("LongSessionNotStarted");
        };
        let phase_acknowledged = std::mem::take(&mut state.phase_acknowledged);
        let input = match self.input.receipt() {
            Ok(input) => input.map(|input| super::long_receipt::InputReceipt {
                phase_acknowledged,
                ..input
            }),
            Err(code) => return self.fail(code),
        };
        let phases = std::mem::take(&mut state.phases);
        let measurement_started_ms = phases.first().map_or(0, |phase| phase.observed_ms[0]);
        let measurement_ended_ms = phases.last().map_or(0, |phase| phase.observed_ms[1]);
        let record = LongSessionRecord {
            unit_id: state.unit_id.clone(),
            definition_sha256: state.definition_sha256.clone(),
            started_unix: started,
            ended_unix: state.phase_started,
            measurement_started_ms,
            measurement_ended_ms,
            settlement_started_ms: Some(settlement_started_ms),
            settled_at_ms: None,
            process,
            phases,
            max_poll_gap_seconds: Some(state.max_gap),
            input,
            // Never the driver's claim: the host attests settlement before the record is verified.
            settled: false,
            runtime: None,
            scene: None,
        };
        self.state = None;
        LongProgress::Completed(Box::new(record))
    }

    fn abort(&mut self) -> anyhow::Result<()> {
        self.input.stop();
        self.state = None;
        anyhow::ensure!(self.input.released(), "LongInputReleaseUnverified");
        Ok(())
    }
}

#[path = "save_identity.rs"]
pub(crate) mod save_identity;

/// The production composition: the isolated-session route driver built from the operator's session file.
#[path = "long_session_input.rs"]
pub(crate) mod long_session_input;
#[path = "session_provider.rs"]
pub(crate) mod session_provider;

#[cfg(test)]
#[path = "route_driver_tests.rs"]
mod tests;
