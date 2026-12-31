//! The phases a campaign moves through.
use serde::{Deserialize, Serialize};

/// Campaign progress only. State does not itself authorize any process or mutation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchPhase {
    Requested,
    Preflight,
    Prepared,
    AwaitSafeWindow,
    Paused,
    Launching,
    Attesting,
    Warmup,
    Measuring,
    Sealing,
    Analysing,
    NextArm,
    Diagnosing,
    EligibleAction,
    Confirming,
    Restoring,
    Completed,
    Blocked,
    Aborted,
}

impl ResearchPhase {
    /// Check a transition; persistence and side effects are the resident controller's duty.
    pub fn permits(self, next: Self) -> bool {
        use ResearchPhase::*;
        matches!(
            (self, next),
            (Requested, Preflight)
                | (Preflight, Prepared)
                | (Prepared, AwaitSafeWindow)
                | (AwaitSafeWindow, Paused)
                | (Paused, AwaitSafeWindow)
                | (AwaitSafeWindow, Launching)
                | (Launching, Attesting)
                | (Attesting, Warmup)
                | (Warmup, Measuring)
                | (Launching | Attesting | Warmup | Measuring, Sealing)
                | (Sealing, Analysing)
                | (Analysing, NextArm)
                | (NextArm, AwaitSafeWindow)
                | (Analysing, Diagnosing)
                | (Diagnosing, EligibleAction)
                | (EligibleAction, Confirming)
                | (Confirming, Sealing)
                | (Restoring, Completed | Blocked | Aborted)
        ) || (!matches!(self, Completed | Blocked | Aborted | Restoring) && next == Restoring)
    }
}
