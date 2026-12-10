//! Whether the machine slept during an attempt (PLAN 8.1, suspend gap). The attempt's own clocks are monotonic and
//! stop while suspended, so a session interrupted by sleep would otherwise look whole. The daemon's own detector and
//! threshold are used: the wall clock running ahead of the monotonic one is a resume (a large forward step of the wall
//! clock reads the same, and is refused the same way).

use crate::daemon::lifecycle::{
    DaemonLifecyclePolicy, LifecycleClockSample, SuspendResumeDetector,
};

/// A clock a test installs in place of the machine's.
pub type Clock = Box<dyn FnMut() -> LifecycleClockSample + Send>;

fn machine_clock() -> Clock {
    Box::new(move || LifecycleClockSample {
        boottime_ms: crate::syscall::clock_gettime_ns(libc::CLOCK_BOOTTIME)
            .map_or(0, |value| u128::from(value / 1_000_000)),
        monotonic_ms: crate::syscall::clock_gettime_ns(libc::CLOCK_MONOTONIC)
            .map_or(0, |value| u128::from(value / 1_000_000)),
    })
}

pub struct SuspendWatch {
    clock: Clock,
    detector: SuspendResumeDetector,
}

impl Default for SuspendWatch {
    fn default() -> Self {
        Self::on(machine_clock())
    }
}

impl SuspendWatch {
    pub fn on(clock: Clock) -> Self {
        Self {
            clock,
            detector: SuspendResumeDetector::with_policy(&DaemonLifecyclePolicy::default()),
        }
    }

    /// Start watching afresh, from now.
    pub fn arm(&mut self) {
        self.detector = SuspendResumeDetector::with_policy(&DaemonLifecyclePolicy::default());
        let sample = (self.clock)();
        let _ = self.detector.observe(sample);
    }

    /// Whether a sleep happened since the last look.
    pub fn slept(&mut self) -> bool {
        let sample = (self.clock)();
        self.detector.observe(sample).is_some()
    }
}
