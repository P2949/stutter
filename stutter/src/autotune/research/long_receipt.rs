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
    /// When the input was told to begin the phase and when it was closed, in monotonic milliseconds since the launch
    /// attempt began. Scene admission and every route phase use this same origin. The seconds above are planned boundaries.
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
    /// Frozen destination identity the work unit authorizes (socket and isolated session).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination_sha256: Option<String>,
    pub display: String,
    pub acknowledged: u32,
    /// The chain over every acknowledged transition in order, each the helper's own answer for the exact key and state it
    /// injected; what the route sent must chain to the same value.
    #[serde(default)]
    pub transcript_sha256: String,
    /// The exact phase script whose transitions the sender and helper acknowledged.
    #[serde(default)]
    pub script: Vec<super::scripted_input::PhaseScript>,
    #[serde(default)]
    pub script_sha256: String,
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
    /// Attempt-relative monotonic boundaries of confirmed gameplay. These exclude setup/loading and are replayed against
    /// the first and final observed route phase below.
    pub measurement_started_ms: u64,
    pub measurement_ended_ms: u64,
    /// Attempt-relative monotonic boundary when teardown/restoration began, after gameplay measurement ended.
    pub settlement_started_ms: Option<u64>,
    /// Attempt-relative monotonic time at which the host proved game and session teardown complete. `None` is only an
    /// in-flight producer value and cannot pass verification.
    pub settled_at_ms: Option<u64>,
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
    /// The display the session ran on (`display_state`), the same at launch and at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_sha256: Option<String>,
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
    /// Bind durable session ownership to the scheduled attempt before any session resource is exposed.
    fn bind_attempt(
        &mut self,
        _slot: &super::journal::AttemptSlot,
        _unit: &super::long_session::LongWorkUnit,
    ) -> Result<(), &'static str> {
        Ok(())
    }
    /// The game process the host has sighted and attested, or `None` when it is not (yet) there. Called on
    /// every poll; a driver that observes the session uses it, one that does not may ignore it.
    fn observe_process(&mut self, _process: Option<SessionProcess>) {}
    /// The launch attempt's monotonic elapsed milliseconds, shared with scene admission. Drivers use this to
    /// express route phase boundaries in the same attempt-relative timeline.
    fn observe_attempt_elapsed_ms(&mut self, _elapsed_ms: Option<u64>) {}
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
    fn bind_attempt(
        &mut self,
        slot: &super::journal::AttemptSlot,
        unit: &super::long_session::LongWorkUnit,
    ) -> Result<(), &'static str> {
        (**self).bind_attempt(slot, unit)
    }
    fn prepare(&mut self) -> Result<(), &'static str> {
        (**self).prepare()
    }
    fn retire(&mut self) -> Result<(), &'static str> {
        (**self).retire()
    }
    fn observe_process(&mut self, process: Option<SessionProcess>) {
        (**self).observe_process(process);
    }
    fn observe_attempt_elapsed_ms(&mut self, elapsed_ms: Option<u64>) {
        (**self).observe_attempt_elapsed_ms(elapsed_ms);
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

/// Replay the frozen phase script and its release transitions. This independently derives both the helper transcript and
/// the cumulative phase counts; the receipt's strings and counts are not accepted as their own proof.
fn script_transcript_consistent(phases: &[Phase], input: &InputReceipt) -> Option<Vec<i128>> {
    use std::collections::{BTreeMap, BTreeSet};

    use super::scripted_input::{Key, script_sha256_of, seat_socket_sink::chain};

    fn send(
        transcript: &mut String,
        sequence: &mut u32,
        held: &mut Vec<Key>,
        key: Key,
        down: bool,
    ) -> bool {
        let Some(next) = sequence.checked_add(1) else {
            return false;
        };
        *sequence = next;
        *transcript = chain(transcript, next, key, down);
        if down {
            if !held.contains(&key) {
                held.push(key);
            }
        } else {
            held.retain(|held| *held != key);
        }
        true
    }

    if input.script.is_empty() || input.script_sha256 != script_sha256_of(&input.script) {
        return None;
    }
    let scripts: BTreeMap<_, _> = input
        .script
        .iter()
        .map(|script| (script.phase.as_str(), script))
        .collect();
    if scripts.len() != input.script.len()
        || input.script.iter().any(|script| script.phase.is_empty())
        || input
            .script
            .iter()
            .map(|script| script.steps.len())
            .try_fold(0usize, usize::checked_add)
            .is_none_or(|steps| steps > MAX_ACK_TIMES)
    {
        return None;
    }
    let names: BTreeSet<_> = phases.iter().map(|phase| phase.name.as_str()).collect();
    if names != scripts.keys().copied().collect() {
        return None;
    }

    let (mut transcript, mut sequence) = (String::new(), 0u32);
    let mut held = Vec::<Key>::new();
    let mut phase_counts = Vec::with_capacity(phases.len());
    let mut expected = Vec::<i128>::new();
    for (index, phase) in phases.iter().enumerate() {
        if index > 0 {
            for key in std::mem::take(&mut held) {
                expected.push(i128::from(phase.observed_ms[0]));
                if !send(&mut transcript, &mut sequence, &mut held, key, false) {
                    return None;
                }
            }
        }
        let script = scripts.get(phase.name.as_str())?;
        let duration_ms = phase
            .ended_unix
            .checked_sub(phase.started_unix)
            .and_then(|seconds| seconds.checked_mul(1_000))?;
        if script.steps.iter().any(|step| step.at_ms >= duration_ms)
            || script
                .steps
                .windows(2)
                .any(|steps| steps[0].at_ms > steps[1].at_ms)
        {
            return None;
        }
        for step in &script.steps {
            expected.push(i128::from(phase.observed_ms[0]) + i128::from(step.at_ms));
            if !send(
                &mut transcript,
                &mut sequence,
                &mut held,
                step.key,
                step.down,
            ) {
                return None;
            }
        }
        phase_counts.push(sequence);
    }
    for key in std::mem::take(&mut held) {
        expected.push(
            phases
                .last()
                .map_or(0, |phase| i128::from(phase.observed_ms[1])),
        );
        if !send(&mut transcript, &mut sequence, &mut held, key, false) {
            return None;
        }
    }
    (input.acknowledged == sequence
        && input.phase_acknowledged == phase_counts
        && input.transcript_sha256 == transcript)
        .then_some(expected)
}

/// Whether every transition the frozen script owns was acknowledged when it was due. The helper's clock is offset from the route's by
/// one unknown amount, so each acknowledgement bounds that offset by its transition's due time and the most the driver may be late
/// (`MAX_STEP_LATENESS_MS`); the times must be complete, in order, and one offset must satisfy every one of them: an early, late
/// or substituted acknowledgement leaves none, whatever the digests say.
fn transitions_on_time(expected: &[i128], times: &[u64]) -> bool {
    if times.len() != expected.len() || times.windows(2).any(|pair| pair[0] > pair[1]) {
        return false;
    }
    let late = i128::from(super::scripted_input::MAX_STEP_LATENESS_MS);
    let (mut lowest, mut highest) = (i128::MIN, i128::MAX);
    for (due, &acknowledged) in expected.iter().zip(times) {
        let delta = i128::from(acknowledged) - due;
        lowest = lowest.max(delta - late);
        highest = highest.min(delta);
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
    let Some(settlement_started_ms) = record.settlement_started_ms else {
        return Err("LongSessionRestorationBoundaryMissing");
    };
    let Some(settled_at_ms) = record.settled_at_ms else {
        return Err("LongSessionRestorationBoundaryMissing");
    };
    if settled_at_ms > u64::from(authorized_seconds) * 1_000 {
        return Err("LongSessionOutlastedTheAuthorizedWindow");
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
    let Some(first_phase) = record.phases.first() else {
        return Err("LongSessionPhasesInconsistent");
    };
    let Some(last_phase) = record.phases.last() else {
        return Err("LongSessionPhasesInconsistent");
    };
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
    if unit.helper_sha256.as_deref() != Some(input.helper_sha256.as_str())
        || unit.destination_sha256 != input.destination_sha256
    {
        return Err("LongSessionInputBindingMismatch");
    }
    // More acknowledgements than can be timed are refused outright: a timeline of only the first of them is not the session's.
    if input.acknowledged as usize > MAX_ACK_TIMES {
        return Err("LongSessionAckEvidenceOverflow");
    }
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
        || input.acknowledged_at_ms.len() != input.acknowledged as usize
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
    let Some(due) = script_transcript_consistent(&record.phases, input) else {
        return Err("LongSessionTranscriptInconsistent");
    };
    if !transitions_on_time(&due, &input.acknowledged_at_ms) {
        return Err("LongSessionAckTimelineInconsistent");
    }
    let route: Vec<_> = record
        .phases
        .iter()
        .map(|phase| super::route_driver::RouteStep {
            phase: phase.name.clone(),
            seconds: u32::try_from(phase.ended_unix.saturating_sub(phase.started_unix))
                .unwrap_or(u32::MAX),
        })
        .collect();
    if input.script_sha256 != unit.script_sha256
        || super::route_driver::schedule_sha256_of(&route) != unit.route_sha256
    {
        return Err("LongSessionDefinitionComponentsDiffer");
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
            record.measurement_started_ms,
            record.measurement_ended_ms,
        )?;
    }

    if record.measurement_started_ms != first_phase.observed_ms[0] {
        return Err("LongSessionMeasurementStartMismatch");
    }
    if record.measurement_ended_ms != last_phase.observed_ms[1]
        || record.measurement_ended_ms < record.measurement_started_ms
    {
        return Err("LongSessionMeasurementEndMismatch");
    }
    if settled_at_ms < record.measurement_ended_ms {
        return Err("LongSessionRestorationBeforeMeasurementEnd");
    }
    if settlement_started_ms < record.measurement_ended_ms || settled_at_ms < settlement_started_ms
    {
        return Err("LongSessionRestorationBoundaryInconsistent");
    }

    Ok(())
}

#[cfg(test)]
#[path = "long_receipt_tests.rs"]
mod tests;

/// A receipt of a helper that acknowledged one transition in each of `phases` phases, for fixtures.
#[cfg(test)]
pub(crate) fn fixture_input(phases: u32) -> InputReceipt {
    let names: Vec<String> = match phases {
        1 => vec!["route".into()],
        3 => vec!["loading".into(), "travel".into(), "combat".into()],
        count => (0..count).map(|phase| format!("phase-{phase}")).collect(),
    };
    fixture_input_for(&names)
}

#[cfg(test)]
pub(crate) fn fixture_input_for(names: &[String]) -> InputReceipt {
    use super::scripted_input::{
        Key, KeyStep, PhaseScript, script_sha256_of, seat_socket_sink::chain,
    };

    let script: Vec<_> = names
        .iter()
        .enumerate()
        .map(|(index, phase)| PhaseScript {
            phase: phase.clone(),
            // Releases of keys that are not held are valid transitions and keep this fixture inert.
            steps: vec![KeyStep {
                at_ms: 0,
                key: Key::ALL[index % Key::ALL.len()],
                down: false,
            }],
        })
        .collect();
    let mut transcript = String::new();
    for (index, item) in script.iter().enumerate() {
        transcript = chain(&transcript, index as u32 + 1, item.steps[0].key, false);
    }
    InputReceipt {
        helper_pid: 4_000,
        helper_start_ticks: 40,
        helper_sha256: "e".repeat(64),
        destination_sha256: None,
        display: ":99".into(),
        acknowledged: names.len() as u32,
        transcript_sha256: transcript,
        script_sha256: script_sha256_of(&script),
        script,
        acknowledged_at_ms: (0..names.len() as u64).collect(),
        phase_acknowledged: (1..=names.len() as u32).collect(),
    }
}
