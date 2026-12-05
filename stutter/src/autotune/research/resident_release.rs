//! What leaves the observer's memory, and when. An ended window's raw events and epochs go once its chunks are on disk
//! (the caller reads them back to seal the study). A running attempt's events are also handed out in batches, to be
//! written as they accumulate: they stay in memory, since the attempt's guard facts and sealed chunk are made from them.

use super::*;

/// A running attempt's events are written each time this many more have accumulated.
pub const LIVE_BATCH: usize = 10_000;

/// A stretch of the running attempt's events not yet written.
#[derive(Debug)]
pub struct LiveBatch {
    /// The index the attempt's window will have among the study's.
    pub window: usize,
    /// How many batches of this window were written before this one.
    pub sequence: usize,
    /// The position of the first event among the attempt's.
    pub from: usize,
    pub target: ChildTarget,
    pub attempt: Option<u32>,
    pub events: Vec<GuardEvent>,
}

impl ResidentObserver {
    #[cfg(test)]
    pub(crate) fn set_render_nodes_for_test(&mut self, nodes: &[&str]) {
        self.game_render_nodes.fixed = Some(nodes.iter().map(|n| (*n).to_owned()).collect());
    }

    /// Let go of the raw events and epochs of the first `count` ended windows, once they are on disk.
    pub fn release_windows(&mut self, count: usize) {
        let count = count.min(self.finished.len());
        for window in self.finished.iter_mut().take(count) {
            window.guard_events = Vec::new();
            window.epochs = Vec::new();
        }
        self.released = self.released.max(count);
    }

    /// How many of the first ended windows hold their events and epochs only on disk.
    pub fn released(&self) -> usize {
        self.released
    }

    /// The next full batch of the running attempt's events, if that many have accumulated.
    pub fn live_batch(&self) -> Option<LiveBatch> {
        let running = self.running.as_ref()?;
        let from = running.live_batches * LIVE_BATCH;
        let events = running.guard_events.get(from..from + LIVE_BATCH)?;
        Some(LiveBatch {
            window: self.finished.len(),
            sequence: running.live_batches,
            from,
            target: running.target,
            attempt: running.attempt,
            events: events.to_vec(),
        })
    }

    /// The batch `live_batch` gave is on disk.
    pub fn live_batch_written(&mut self, window: usize, sequence: usize) {
        if window == self.finished.len()
            && let Some(running) = self.running.as_mut()
            && running.live_batches == sequence
        {
            running.live_batches += 1;
        }
    }
}
