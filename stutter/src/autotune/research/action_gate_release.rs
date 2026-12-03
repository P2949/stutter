//! How an experiment ends, as the controller reports it, and the campaign's request to end a kept one. A keep is a
//! legitimate verdict, but a research action must be restored inside the attempt (and the control's load) that applied it,
//! so near the end of either the campaign asks the runtime to release what it kept through its normal path. The request
//! applies nothing and decides nothing; the `kept` verdict stays on the receipt.

use stutter_core::ids::ExperimentId;

use super::{ActionGate, ChildTarget, SharedActionGate};
use crate::autotune::research::{
    ResearchAction,
    action_child::{ActionRequest, Refusal},
};

/// What the campaign asks of the runtime, until the next attempt's game replaces this one.
#[derive(Default)]
pub(super) struct Requests {
    /// Release what was kept; an open comparison keeps running.
    release: bool,
    /// Give back everything, an open comparison included: the game is about to be stopped.
    stop: bool,
    /// Nothing further may be applied to this game.
    pub(super) stopping: bool,
}

impl ActionGate {
    /// The controller reports how one of its experiments ended.
    pub fn note_ended(&mut self, id: &ExperimentId, end: (&str, &str, serde_json::Value)) {
        self.last_end = Some((id.clone(), end.0.to_owned(), end.1.to_owned(), end.2));
    }

    pub(super) fn end_of(
        &self,
        transaction: Option<&ExperimentId>,
    ) -> Option<(String, String, serde_json::Value)> {
        let (id, ended, reason, evidence) = self.last_end.as_ref()?;
        (Some(id) == transaction).then(|| (ended.clone(), reason.clone(), evidence.clone()))
    }

    /// Ask the runtime to release any kept action.
    pub fn request_release(&mut self) {
        self.requests.release = true;
    }

    /// Take the request, once.
    pub fn take_release_request(&mut self) -> bool {
        std::mem::take(&mut self.requests.release)
    }

    /// The game is about to be stopped: nothing further is applied to it, and whether an action is still held, in which
    /// case the runtime is asked for it back and the game must not be stopped yet.
    pub fn request_stop(&mut self) -> bool {
        self.requests.stopping = true;
        let held = self.is_busy();
        self.requests.stop |= held;
        held
    }

    /// Take the stop request, once.
    pub fn take_stop_request(&mut self) -> bool {
        std::mem::take(&mut self.requests.stop)
    }
}

impl ActionGate {
    /// Every game an action was seen applied to since arming, with the unix second it was.
    pub fn applied_to(&self) -> &[(ChildTarget, u64)] {
        &self.applied_to
    }

    /// Whether the armed scope refuses `other` for being the wrong target, asked of a copy of the scope so that
    /// nothing is granted. `None` when that cannot be told apart: no scope, or an action already outstanding.
    pub fn refuses_other_target(
        &self,
        action: ResearchAction,
        other: ChildTarget,
        now_unix: u64,
    ) -> Option<bool> {
        let mut copy = self.scope.as_ref()?.clone();
        match copy.authorize(ActionRequest {
            action,
            target: other,
            now_unix,
        }) {
            Ok(_) => Some(false),
            Err(Refusal::WrongTarget) => Some(true),
            Err(_) => None,
        }
    }

    /// The wrong-target refusal as the live gate gives it: the armed scope itself is asked, with the same request, and
    /// refuses it. A copy is asked first, so that were the scope ever to grant it nothing would be taken from the live one;
    /// `Some(true)` is the live scope's own `WrongTarget`, `Some(false)` a grant or another refusal, `None` when it cannot
    /// be told apart (no scope, an action outstanding).
    pub fn refuses_other_target_live(
        &mut self,
        action: ResearchAction,
        other: ChildTarget,
        now_unix: u64,
    ) -> Option<bool> {
        let asked = self.refuses_other_target(action, other, now_unix);
        if asked != Some(true) {
            return asked;
        }
        match self.scope.as_mut()?.authorize(ActionRequest {
            action,
            target: other,
            now_unix,
        }) {
            Err(Refusal::WrongTarget) => Some(true),
            _ => Some(false),
        }
    }

    /// Whether `permit` would grant now, without granting.
    #[cfg(test)]
    pub fn would_permit(&self, action: ResearchAction, target: ChildTarget, now_unix: u64) -> bool {
        self.attempt_on
            && !self.requests.stopping
            && !self.is_busy()
            && self.refuses_other_target(action, target, now_unix) == Some(false)
    }

    /// The worker's outstanding mutation tokens, read now; `None` when they cannot be read.
    pub fn outstanding_tokens(&self) -> Option<u32> {
        (self.tokens)()
    }
}

/// Whether stopping the game must wait for an action to be restored while the game can still be read. A gate whose lock
/// is poisoned can say nothing, so it holds.
pub fn holds_stop(gate: &SharedActionGate) -> bool {
    gate.lock().map_or(true, |mut gate| gate.request_stop())
}
