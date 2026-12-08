//! The resident host-facts refresh and its generations (Audit 36 section 6.2). The channel outlives each refresh task, so an
//! observation queued by a task that has since stopped could otherwise reach a later admission. Every task tags what it sends
//! with its own generation, and only the running task's generation is current: anything older is dropped unread.
use tokio::{sync::mpsc, task::JoinHandle};

use super::super::research::{CampaignFacts, host::HostFactsError};

pub(super) type HostFacts = Result<CampaignFacts, HostFactsError>;
pub(super) type Observation = (u64, HostFacts);

pub(super) struct HostRefresh {
    sender: Option<mpsc::Sender<Observation>>,
    task: Option<JoinHandle<()>>,
    generation: u64,
}

impl HostRefresh {
    /// A refresh that can run only when it has a sender (a research socket is configured).
    pub(super) fn new(sender: Option<mpsc::Sender<Observation>>) -> Self {
        Self {
            sender,
            task: None,
            generation: 0,
        }
    }

    /// Start a task of a new generation unless one runs: `spawn` gets that generation and the sender.
    pub(super) fn start(
        &mut self,
        spawn: impl FnOnce(u64, mpsc::Sender<Observation>) -> JoinHandle<()>,
    ) {
        if self.task.is_some() {
            return;
        }
        if let Some(sender) = self.sender.clone() {
            self.generation += 1;
            self.task = Some(spawn(self.generation, sender));
        }
    }

    /// Stop the running task; whatever it already queued is no longer current.
    pub(super) fn stop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.generation += 1;
    }

    pub(super) fn active(&self) -> bool {
        self.task.is_some()
    }

    /// Whether an observation tagged `generation` comes from the running task.
    pub(super) fn current(&self, generation: u64) -> bool {
        self.task.is_some() && generation == self.generation
    }
}

impl Drop for HostRefresh {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
#[path = "session_host_refresh_tests.rs"]
mod tests;
