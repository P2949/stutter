//! Frame events held for an attempt: origin-less ones from the monitor, and placed ones from the managed source.

use super::{ChildTarget, GuardEvent, OriginOf, ResidentObserver};
use crate::{autotune::cpu_throttle::CpuCounters, recorder::FrameEvent};

impl ResidentObserver {
    /// The CPU's cumulative counters, as the runtime read them beside an interval, and the proxy election in force.
    pub fn observe_cpu_throttle(
        &mut self,
        source_ms: u64,
        counters: CpuCounters,
        no_notice_accepted: bool,
    ) {
        let at = self.now();
        if let Some(running) = self.running.as_mut() {
            running
                .window
                .accept_no_power_limit_notice(no_notice_accepted);
            running
                .window
                .push_cpu_throttle(source_ms, counters.thermal);
            running
                .window
                .push_cpu_power_limit(source_ms, counters.power_limit);
            running.keep(GuardEvent::CpuThrottle {
                at,
                source_ms,
                thermal: counters.thermal,
                power_limit: counters.power_limit,
                no_notice_accepted,
            });
        }
    }

    /// Frames lost with no later frame to carry the count, sealed by the producer's own attempt.
    pub fn seal_frame_loss(&mut self, lost: u64, producer: (u32, u64)) {
        let own = |target: ChildTarget| (u32::from(target.pid), target.start_ticks) == producer;
        let at = self.now();
        if lost > 0
            && let Some(running) = self.running.as_mut().filter(|running| own(running.target))
        {
            running.keep(GuardEvent::FrameLoss { at, lost });
        }
    }

    /// A frame event while the attempt runs, held for the foreground frame-tail guard.
    pub fn observe_frame(&mut self, frame: &FrameEvent) {
        self.keep_frame(frame, self.now(), None);
    }

    /// A frame whose placement on the monitor clock was measured (Audit 32 section 5), kept with that origin.
    pub fn observe_sourced_frame(
        &mut self,
        frame: &FrameEvent,
        origin: OriginOf,
        producer: (u32, u64),
    ) {
        // A source bound to another process than the one attested for this attempt is another game's frames.
        let own = |target: ChildTarget| (u32::from(target.pid), target.start_ticks) == producer;
        if !self
            .running
            .as_ref()
            .is_some_and(|running| own(running.target))
        {
            return;
        }
        self.keep_frame(frame, self.now(), Some(origin));
    }

    /// As `observe_frame`, for a frame seen at `at` (unix seconds).
    pub fn observe_frame_at(&mut self, frame: &FrameEvent, at: u64, origin: Option<OriginOf>) {
        self.keep_frame(frame, at, origin);
    }

    fn keep_frame(&mut self, frame: &FrameEvent, at: u64, origin: Option<OriginOf>) {
        if let Some(running) = self.running.as_mut() {
            running.window.push_frame(frame.clone());
            let event = frame.clone();
            running.keep(GuardEvent::Frame { at, origin, event });
        }
    }
}
