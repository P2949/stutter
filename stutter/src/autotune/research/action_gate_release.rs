//! How an experiment ends, as the controller reports it, and the campaign's request to end a kept one. A keep is a
//! legitimate verdict, but a research action must be restored inside the attempt (and the control's load) that applied it,
//! so near the end of either the campaign asks the runtime to release what it kept through its normal path. The request
//! applies nothing and decides nothing; the `kept` verdict stays on the receipt.

use stutter_core::ids::ExperimentId;

use super::ActionGate;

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
        self.release_requested = true;
    }

    /// Take the request, once.
    pub fn take_release_request(&mut self) -> bool {
        std::mem::take(&mut self.release_requested)
    }
}

impl ActionGate {
    /// The worker's outstanding mutation tokens, read now; `None` when they cannot be read.
    pub fn outstanding_tokens(&self) -> Option<u32> {
        (self.tokens)()
    }
}
