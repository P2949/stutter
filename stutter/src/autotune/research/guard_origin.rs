//! Where a Frame or GPU guard event's time came from (Audit 30 section 4). A producer that can state it attaches a `SourceOrigin`
//! to each event it hands the recorder; the research guards then refuse to place events whose origin is unknown, delayed,
//! uncertain beyond the phase tolerance, or not one steady source generation. Events with no origin at all are the legacy,
//! descriptive run-level evidence: they keep their existing placement and no stronger claim is made for them.
use serde::{Deserialize, Serialize};

use super::GuardEvent;

/// The most a source clock's relation to the scheduler clock may be uncertain by and still place an event in a phase (the 2 ms bound
/// of the direct-frame criterion).
pub const MAX_UNCERTAINTY_NS: u64 = 2_000_000;
/// The most a GPU sample's collection may be from its stamp and still be placed (Audit 32 section 5): the GPU bracket need not meet
/// the frame rule, only the phase-boundary allowance every sampled event is already placed with.
pub const MAX_GPU_UNCERTAINTY_NS: u64 =
    crate::autotune::research::action_epochs::UNCERTAINTY_MS * 1_000_000;
/// The step a frame source's measured bound is stated in.
pub const FRAME_BOUND_STEP_NS: u64 = 250_000;

/// A measured bound as its source states it: rounded up to the source's calibration class, so a steady source is one descriptor in
/// an attempt's table rather than one per event. Frames step by `FRAME_BOUND_STEP_NS`; GPU samples by powers of two.
pub fn stated_bound(measured_ns: u64, frame: bool) -> u64 {
    if frame {
        measured_ns
            .div_ceil(FRAME_BOUND_STEP_NS)
            .saturating_mul(FRAME_BOUND_STEP_NS)
    } else {
        measured_ns
            .max(1)
            .checked_next_power_of_two()
            .unwrap_or(u64::MAX)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OriginClock {
    Monotonic,
    Boottime,
    /// The producer cannot say which clock stamped the event.
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceOrigin {
    pub boot_id: String,
    pub clock: OriginClock,
    /// The source's own epoch and generation: a reset, restart, suspend or replacement changes one of them.
    pub epoch: u64,
    pub generation: u64,
    /// The measured bound on this source's clock relation to the scheduler clock.
    pub uncertainty_ns: u64,
    /// The stamp was taken when the event was acquired, not when it was read or delivered.
    pub acquired: bool,
    /// The key of the monitor clock anchor the source mapped its stamps onto (Audit 34 section 4): `MonitorClockAnchor::key`, a
    /// digest of its boot and origin bracket, checked against the scheduler timings' own anchor before any event is placed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_key: Option<std::num::NonZeroU64>,
    /// Events the source dropped before this one (a loss makes its sequence incomplete).
    pub lost_before: u64,
}

/// What a source states once per boot, clock domain, epoch, generation and calibration (Audit 32 section 5): an attempt's evidence
/// keeps one table of these and each event names its entry by a stable id, instead of repeating the whole origin per event.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceDescriptor {
    pub boot_id: String,
    pub clock: OriginClock,
    pub epoch: u64,
    pub generation: u64,
    pub uncertainty_ns: u64,
    pub acquired: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_key: Option<std::num::NonZeroU64>,
}

impl SourceDescriptor {
    pub fn of(origin: &SourceOrigin) -> Self {
        Self {
            boot_id: origin.boot_id.clone(),
            clock: origin.clock,
            epoch: origin.epoch,
            generation: origin.generation,
            uncertainty_ns: origin.uncertainty_ns,
            acquired: origin.acquired,
            anchor_key: origin.anchor_key,
        }
    }

    /// The stable id: a digest of the descriptor itself, so the same source is named the same in every batch and chunk, and an
    /// edited descriptor no longer answers to its id.
    pub fn id(&self) -> String {
        let digest = stutter_core::hash::sha256_hex(&serde_json::to_vec(self).unwrap_or_default());
        digest[..16].to_owned()
    }

    pub fn origin(&self, lost_before: u64) -> SourceOrigin {
        SourceOrigin {
            boot_id: self.boot_id.clone(),
            clock: self.clock,
            epoch: self.epoch,
            generation: self.generation,
            uncertainty_ns: self.uncertainty_ns,
            acquired: self.acquired,
            anchor_key: self.anchor_key,
            lost_before,
        }
    }
}

fn sound(origin: &SourceOrigin, max_ns: u64) -> bool {
    !origin.boot_id.is_empty()
        && origin.clock != OriginClock::Unknown
        && origin.acquired
        && origin.lost_before == 0
        && origin.uncertainty_ns <= max_ns
}

/// Whether the events' origins allow them to be placed: for each of the two sources, either none carries an origin (legacy), or
/// every event does, each is sound within its source's tolerance, and they are one boot, epoch and generation throughout the attempt.
pub(super) fn origins_sound(events: &[GuardEvent]) -> bool {
    let frames: Vec<Option<&SourceOrigin>> = events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Frame { origin, .. } => Some(origin.as_ref()),
            _ => None,
        })
        .collect();
    let gpu: Vec<Option<&SourceOrigin>> = events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Gpu { origin, .. } => Some(origin.as_ref()),
            _ => None,
        })
        .collect();
    // Rows lost with no later frame to carry the count still make the frame sequence incomplete.
    let sealed_loss = events
        .iter()
        .any(|event| matches!(event, GuardEvent::FrameLoss { lost, .. } if *lost > 0));
    !sealed_loss && steady(&frames, MAX_UNCERTAINTY_NS) && steady(&gpu, MAX_GPU_UNCERTAINTY_NS)
}

/// Whether every Frame and GPU origin names exactly the monitor anchor the scheduler timings are on (Audit 34 section 4): the same
/// boot and the same origin bracket. An origin with no stated anchor, or another one (a restarted monitor on the same boot, another
/// boot), is not placed against these timings. Events with no origin at all stay legacy.
///
/// The anchor relates the monitor's `CLOCK_MONOTONIC` to the scheduler clock, and placement reads every stamp through it, so only
/// a stamp already in that domain is placed (Audit 35 section 7.3). The descriptor carries no measured conversion from another
/// clock: a `Boottime` or `Unknown` stamp is never placed, even on the right anchor.
pub(super) fn origins_bound(
    events: &[GuardEvent],
    anchor: &crate::metrics::source_clock::MonitorClockAnchor,
) -> bool {
    let key = Some(anchor.key());
    events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Frame { origin, .. } | GuardEvent::Gpu { origin, .. } => origin.as_ref(),
            _ => None,
        })
        .all(|origin| {
            origin.clock == OriginClock::Monotonic
                && origin.boot_id == anchor.boot_id
                && origin.anchor_key == key
        })
}

/// The widest bound any placed source states: containment is widened by it (Audit 34 section 4).
pub(super) fn widest_bound_ns(events: &[GuardEvent], frame: bool) -> u64 {
    events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Frame { origin, .. } if frame => origin.as_ref(),
            GuardEvent::Gpu { origin, .. } if !frame => origin.as_ref(),
            _ => None,
        })
        .map(|origin| origin.uncertainty_ns)
        .max()
        .unwrap_or(0)
}

fn steady(origins: &[Option<&SourceOrigin>], max_ns: u64) -> bool {
    if origins.iter().all(Option::is_none) {
        return true;
    }
    let Some(first) = origins.first().copied().flatten() else {
        return false;
    };
    origins.iter().all(|origin| {
        origin.is_some_and(|origin| {
            sound(origin, max_ns)
                && origin.boot_id == first.boot_id
                && origin.clock == first.clock
                && (origin.epoch, origin.generation) == (first.epoch, first.generation)
        })
    })
}

#[cfg(test)]
#[path = "guard_origin_tests.rs"]
mod tests;

/// A sound, steady origin for admitted-rate fixtures: one boot, the monotonic clock, one epoch and generation, a bound inside the
/// direct-frame rule. No physical calibration is claimed from it.
#[cfg(test)]
pub(crate) fn fixture_origin() -> SourceOrigin {
    SourceOrigin {
        boot_id: "00000000-0000-0000-0000-000000000001".into(),
        clock: OriginClock::Monotonic,
        epoch: 1,
        generation: 1,
        uncertainty_ns: 1_000_000,
        acquired: true,
        anchor_key: None,
        lost_before: 0,
    }
}

/// `fixture_origin` bound to the anchor of the scheduler timing its events are placed against.
#[cfg(test)]
pub(crate) fn fixture_origin_on(
    anchor: &crate::metrics::source_clock::MonitorClockAnchor,
) -> SourceOrigin {
    SourceOrigin {
        boot_id: anchor.boot_id.clone(),
        anchor_key: Some(anchor.key()),
        ..fixture_origin()
    }
}
