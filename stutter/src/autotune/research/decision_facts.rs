//! The facts a resource deferral was decided from, recorded with the decision so a verifier can recompute it. The
//! final aggregate usage is not an explanation of why a study was skipped; these are.

use serde::{Deserialize, Serialize};

use super::{
    child_study::{
        ByteFacts, ChildStudy, TimeFeasibility, time_feasibility,
        would_consume_the_evidence_reserve, would_consume_the_mandatory_reserve,
    },
    driver_attempts::TimeFacts,
};

/// The reasons whose decision is a pure function of recorded facts.
pub(crate) const REPLAYABLE_REASONS: [&str; 3] = [
    "DeferredActiveTime",
    "DeferredMandatoryReserve",
    "DeferredEvidenceReserve",
];

/// The inputs of the deferral predicates at the moment a study was deferred.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionFactsV1 {
    pub remaining_seconds: u64,
    pub pilot_arms: u32,
    pub short_min: u64,
    pub long_min: u64,
    pub short_max: u64,
    pub long_max: u64,
    /// What the undecided mandatory studies still need, in seconds.
    pub mandatory_floor_seconds: u64,
    /// The study is a needed control or the action study the campaign still requires: never deferred for a reserve.
    pub exempt: bool,
    /// Evidence bytes used, the cap and the cost of one attempt, when any attempt had been recorded.
    pub bytes: Option<(u64, u64, u64)>,
    pub mandatory_attempts: u64,
}

impl DecisionFactsV1 {
    pub(crate) fn capture(
        time: TimeFacts,
        mandatory_floor_seconds: u64,
        exempt: bool,
        bytes: Option<ByteFacts>,
        mandatory_attempts: u64,
    ) -> Self {
        Self {
            remaining_seconds: time.remaining,
            pilot_arms: time.pilot_arms,
            short_min: time.short_min,
            long_min: time.long_min,
            short_max: time.short_max,
            long_max: time.long_max,
            mandatory_floor_seconds,
            exempt,
            bytes: bytes.map(|b| (b.used, b.cap, b.per_attempt)),
            mandatory_attempts,
        }
    }

    fn time(&self) -> TimeFacts {
        TimeFacts {
            remaining: self.remaining_seconds,
            pilot_arms: self.pilot_arms,
            short_min: self.short_min,
            long_min: self.long_min,
            short_max: self.short_max,
            long_max: self.long_max,
        }
    }

    /// Whether `reason` follows from these facts for `study`, by the same predicates the producer used.
    pub(crate) fn replays(&self, study: &ChildStudy, reason: &str) -> bool {
        match reason {
            "DeferredActiveTime" => {
                time_feasibility(study, self.time()) == TimeFeasibility::Impossible
            }
            "DeferredMandatoryReserve" => would_consume_the_mandatory_reserve(
                study,
                self.time(),
                self.mandatory_floor_seconds,
                self.exempt,
            ),
            "DeferredEvidenceReserve" => would_consume_the_evidence_reserve(
                study,
                self.bytes.map(|(used, cap, per_attempt)| ByteFacts {
                    used,
                    cap,
                    per_attempt,
                }),
                self.mandatory_attempts,
                self.exempt,
            ),
            _ => false,
        }
    }
}
