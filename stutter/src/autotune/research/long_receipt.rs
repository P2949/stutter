//! The producer side of a CP-LONG session (PLAN section 7): the lifecycle a driver must follow, the
//! evidence record a completed session leaves, and the verifier that decides whether that record
//! stands for the work unit that was authorized. The native benchmark is a short fixed scene and its
//! FPS is never a long-session result; a long session is a route played inside the game for the
//! work unit's whole duration, with the controller observing, diagnosing, acting and settling.
//!
//! No physical driver exists: nothing in this repository can play a route in the game. The
//! `UnavailableDriver` says so explicitly, so a long study is blocked with a typed reason rather than
//! silently run on the benchmark. A real driver implements `LongSessionDriver`, and whatever it
//! produces is accepted only through `verify`, which does not trust the driver's own claims.

use super::long_session::LongWorkUnit;

/// Phases of a session must be accounted for to at least this share of its elapsed time, so a
/// session cannot claim its duration while most of it was unobserved.
const MIN_PHASE_COVERAGE_PERCENT: u64 = 90;

/// One observed phase of the route (for example loading, travel, combat), inside the session.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub name: String,
    pub started_unix: u64,
    pub ended_unix: u64,
    /// When the input was told to begin the phase and when it was closed, as observed, in monotonic milliseconds since
    /// the route started. The seconds above are the planned boundaries.
    pub observed_ms: [u64; 2],
}

/// The most acknowledgement times one receipt keeps.
pub const MAX_ACK_TIMES: usize = 4_096;

/// Where a route's inputs went: the verified helper, the display it was bound to and the transitions it acknowledged.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputReceipt {
    pub helper_pid: u32,
    pub helper_start_ticks: u64,
    pub helper_sha256: String,
    pub display: String,
    pub acknowledged: u32,
    /// The chain over every acknowledged transition in order, each the helper's own answer for the exact key and state it
    /// injected; what the route sent must chain to the same value.
    #[serde(default)]
    pub transcript_sha256: String,
    /// When each of the first transitions was acknowledged, in milliseconds on the monotonic clock since the helper was
    /// connected.
    pub acknowledged_at_ms: Vec<u64>,
    /// How many transitions had been acknowledged when each phase closed, in phase order: those up to a phase's number
    /// and past the one before it were that phase's. Filled by the route, which knows the phases.
    #[serde(default)]
    pub phase_acknowledged: Vec<u32>,
}

/// The game process the session ran in, as the controller attested it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionProcess {
    pub pid: stutter_core::ids::Pid,
    pub start_ticks: u64,
    pub uid: u32,
}

/// What a completed session leaves.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongSessionRecord {
    pub unit_id: String,
    /// The work unit's definition digest, as the driver says it played it.
    pub definition_sha256: String,
    pub started_unix: u64,
    pub ended_unix: u64,
    pub process: SessionProcess,
    pub phases: Vec<Phase>,
    /// The longest silence between two looks at the running route, the bound on how long a scheduled input
    /// could have gone undelivered. A record without one cannot show the route was driven throughout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_poll_gap_seconds: Option<u64>,
    /// Present when the input is a bound helper.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<InputReceipt>,
    /// The game process tree is proven settled after the session.
    pub settled: bool,
    /// What the game had mapped when the route completed, read before it was stopped.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime: Option<super::loaded_runtime::RuntimeWitness>,
    /// The raw scene observations of the provider that witnessed the session, when the unit froze a scene contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<super::scene_witness::SceneReceipt>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum LongProgress {
    Running,
    Completed(Box<LongSessionRecord>),
    /// The session ended without completing the route; the reason is typed.
    Failed(&'static str),
}

/// The lifecycle a producer follows: start the session for a unit, poll it to its end, and abort it
/// (the abort must prove the game settled, or say it cannot).
pub trait LongSessionDriver {
    /// The game process the host has sighted and attested, or `None` when it is not (yet) there. Called on
    /// every poll; a driver that observes the session uses it, one that does not may ignore it.
    fn observe_process(&mut self, _process: Option<SessionProcess>) {}
    /// Whether this driver could play `unit` at all, decided from what exists before anything is launched.
    fn check(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str>;
    /// Bring up whatever the game must be launched into, before it is launched.
    fn prepare(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    /// Take it down again, once the game is proven gone; `Err` when its teardown is not proven.
    fn retire(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    fn start(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str>;
    fn poll(&mut self) -> LongProgress;
    fn abort(&mut self) -> anyhow::Result<()>;
}

impl<D: LongSessionDriver + ?Sized> LongSessionDriver for Box<D> {
    fn prepare(&mut self) -> Result<(), &'static str> {
        (**self).prepare()
    }
    fn retire(&mut self) -> Result<(), &'static str> {
        (**self).retire()
    }
    fn observe_process(&mut self, process: Option<SessionProcess>) {
        (**self).observe_process(process);
    }
    fn check(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        (**self).check(unit)
    }
    fn start(&mut self, unit: &LongWorkUnit) -> Result<(), &'static str> {
        (**self).start(unit)
    }
    fn poll(&mut self) -> LongProgress {
        (**self).poll()
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        (**self).abort()
    }
}

/// The driver this build has: it cannot play a route, and says so.
pub struct UnavailableDriver;

impl LongSessionDriver for UnavailableDriver {
    fn check(&mut self, _unit: &LongWorkUnit) -> Result<(), &'static str> {
        Err("BlockedNoLongSessionDriver")
    }

    fn start(&mut self, _unit: &LongWorkUnit) -> Result<(), &'static str> {
        Err("BlockedNoLongSessionDriver")
    }

    fn poll(&mut self) -> LongProgress {
        LongProgress::Failed("BlockedNoLongSessionDriver")
    }

    fn abort(&mut self) -> anyhow::Result<()> {
        // Nothing was ever started, so there is nothing to settle.
        Ok(())
    }
}

/// Whether the acknowledgement times and the phases tell one story. The helper's clock and the route's start from different
/// origins, so a single unknown offset is allowed between them; but every acknowledgement a phase owns (those counted past
/// the phase before and up to its own number) must fall inside that phase's observed window under that one offset. The
/// offset is bounded above by each phase's first acknowledgement and below by its last, and there must be one that fits all.
fn ack_timeline_consistent(phases: &[Phase], input: &InputReceipt) -> bool {
    let times = &input.acknowledged_at_ms;
    let (mut lowest, mut highest) = (i128::MIN, i128::MAX);
    let mut from = 0usize;
    for (phase, &upto) in phases.iter().zip(&input.phase_acknowledged) {
        let upto = (upto as usize).min(times.len());
        if from < upto {
            let (first, last) = (i128::from(times[from]), i128::from(times[upto - 1]));
            let [begun, closed] = phase.observed_ms.map(i128::from);
            highest = highest.min(first - begun);
            lowest = lowest.max(last - closed);
        }
        from = upto.max(from);
    }
    lowest <= highest
}

/// Whether a record stands for the authorized session of `unit` within `authorized_seconds`.
pub fn verify(
    record: &LongSessionRecord,
    unit: &LongWorkUnit,
    authorized_seconds: u32,
) -> Result<(), &'static str> {
    if record.unit_id != unit.id || record.definition_sha256 != unit.definition_sha256 {
        return Err("LongSessionNotTheAuthorizedUnit");
    }
    let Some(elapsed) = record.ended_unix.checked_sub(record.started_unix) else {
        return Err("LongSessionTimeReversed");
    };
    // The whole route must have been played, and never past the authorized window.
    if elapsed < u64::from(unit.duration_seconds) {
        return Err("LongSessionShorterThanTheUnit");
    }
    if elapsed > u64::from(authorized_seconds) {
        return Err("LongSessionOutlastedTheAuthorizedWindow");
    }
    if record.process.pid.as_u32() == 0 || record.process.start_ticks == 0 {
        return Err("LongSessionProcessNotIdentified");
    }
    if !record.settled {
        return Err("LongSessionNotSettled");
    }
    match record.max_poll_gap_seconds {
        None => return Err("LongSessionDeliveryUnproven"),
        Some(gap) if gap > super::route_driver::MAX_POLL_GAP_SECONDS => {
            return Err("LongSessionInputGap");
        }
        Some(_) => {}
    }
    // Phases lie inside the session, do not overlap, and account for almost all of it.
    let mut covered = 0u64;
    let mut previous_end = record.started_unix;
    for phase in &record.phases {
        if phase.started_unix < previous_end
            || phase.ended_unix < phase.started_unix
            || phase.ended_unix > record.ended_unix
        {
            return Err("LongSessionPhasesInconsistent");
        }
        covered += phase.ended_unix - phase.started_unix;
        previous_end = phase.ended_unix;
    }
    if covered * 100 < elapsed * MIN_PHASE_COVERAGE_PERCENT {
        return Err("LongSessionMostlyUnobserved");
    }
    // What was observed agrees with what was planned: in order, each phase lasting its length to within one poll gap.
    let slack_ms = super::route_driver::MAX_POLL_GAP_SECONDS * 1_000;
    let mut observed_end = 0u64;
    for phase in &record.phases {
        let [begun, closed] = phase.observed_ms;
        let planned_ms = phase.ended_unix.saturating_sub(phase.started_unix) * 1_000;
        if begun < observed_end
            || closed < begun
            || (closed - begun).abs_diff(planned_ms) > slack_ms
        {
            return Err("LongSessionPhaseTimingInconsistent");
        }
        observed_end = closed;
    }
    // Every authorized unit is a scripted route: one that delivered nothing through a bound helper was not played.
    let Some(input) = record.input.as_ref() else {
        return Err("LongSessionInputReceiptMissing");
    };
    if input.helper_pid == 0
        || input.helper_start_ticks == 0
        || input.helper_sha256.len() != 64
        || input.transcript_sha256.len() != 64
        || !input
            .transcript_sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        || input.display.is_empty()
        || input.acknowledged == 0
        || input.phase_acknowledged.len() != record.phases.len()
        || input
            .phase_acknowledged
            .windows(2)
            .any(|pair| pair[0] > pair[1])
        || input
            .phase_acknowledged
            .last()
            .is_some_and(|&last| last > input.acknowledged)
        || input.acknowledged_at_ms.len() != (input.acknowledged as usize).min(MAX_ACK_TIMES)
        || input
            .acknowledged_at_ms
            .windows(2)
            .any(|pair| pair[0] > pair[1])
    {
        return Err("LongSessionInputReceiptInvalid");
    }

    if !ack_timeline_consistent(&record.phases, input) {
        return Err("LongSessionAckTimelineInconsistent");
    }

    // A unit that froze a scene is played only if an independent witness saw the game in that scene throughout.
    if let Some(contract) = &unit.scene {
        let Some(receipt) = &record.scene else {
            return Err("LongSceneNeverWitnessed");
        };
        super::scene_witness::verify(
            receipt,
            contract,
            record.process,
            elapsed.saturating_mul(1_000),
        )?;
    }

    Ok(())
}

#[cfg(test)]
#[path = "long_receipt_tests.rs"]
mod tests;

/// A receipt of a helper that acknowledged one transition in each of `phases` phases, for fixtures.
#[cfg(test)]
pub(crate) fn fixture_input(phases: u32) -> InputReceipt {
    InputReceipt {
        helper_pid: 4_000,
        helper_start_ticks: 40,
        helper_sha256: "e".repeat(64),
        display: ":99".into(),
        acknowledged: phases,
        transcript_sha256: "f".repeat(64),
        acknowledged_at_ms: (0..u64::from(phases)).collect(),
        phase_acknowledged: (1..=phases).collect(),
    }
}
