//! Where a Frame or GPU guard event's time came from (Audit 30 section 4). A producer that can state it attaches a `SourceOrigin`
//! to each event it hands the recorder; the research guards then refuse to place events whose origin is unknown, delayed,
//! uncertain beyond the phase tolerance, or not one steady source generation. Events with no origin at all are the legacy,
//! descriptive run-level evidence: they keep their existing placement and no stronger claim is made for them.
use serde::{Deserialize, Serialize};

use super::GuardEvent;

/// The most a source clock's relation to the scheduler clock may be uncertain by and still place an event in a phase (the 2 ms bound
/// of the direct-frame criterion).
pub const MAX_UNCERTAINTY_NS: u64 = 2_000_000;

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
            lost_before,
        }
    }
}

fn sound(origin: &SourceOrigin) -> bool {
    !origin.boot_id.is_empty()
        && origin.clock != OriginClock::Unknown
        && origin.acquired
        && origin.lost_before == 0
        && origin.uncertainty_ns <= MAX_UNCERTAINTY_NS
}

/// Whether the events' origins allow them to be placed: for each of the two sources, either none carries an origin (legacy), or
/// every event does, each is sound, and they are one boot, epoch and generation throughout the attempt.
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
    [frames, gpu].iter().all(|source| steady(source))
}

fn steady(origins: &[Option<&SourceOrigin>]) -> bool {
    if origins.iter().all(Option::is_none) {
        return true;
    }
    let Some(first) = origins.first().copied().flatten() else {
        return false;
    };
    origins.iter().all(|origin| {
        origin.is_some_and(|origin| {
            sound(origin)
                && origin.boot_id == first.boot_id
                && origin.clock == first.clock
                && (origin.epoch, origin.generation) == (first.epoch, first.generation)
        })
    })
}

#[cfg(test)]
#[path = "guard_origin_tests.rs"]
mod tests;
