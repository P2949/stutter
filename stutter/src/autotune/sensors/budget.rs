//! The admitted sampling cost of an optional sensor (PLAN 6): a probe over what it was admitted with is rejected.

/// A verdict needs this many measured samples over this much running time.
const MIN_SAMPLES: u32 = 5;
const MIN_WATCHED_NS: u64 = 30_000_000_000;

/// Admitted CPU nanoseconds per second of running: 0.2% of one CPU for a cheap sensor, 1% for a diagnostic one.
pub(super) const CHEAP_ADMITTED_NS_PER_S: u64 = 2_000_000;
pub(super) const EXPENSIVE_ADMITTED_NS_PER_S: u64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CostVerdict {
    /// A guard, or a sensor nothing admits with a figure.
    Unbudgeted,
    /// Too little measured to say; never read as free.
    Unmeasured,
    Within,
    Exceeded,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct CostAccount {
    pub(super) admitted_ns_per_s: Option<u64>,
    spent_ns: u64,
    samples: u32,
    watched_ns: u64,
    last_round_ns: Option<u64>,
}

impl CostAccount {
    /// One sample's CPU time; one that could not be measured counts for nothing.
    pub(super) fn add(&mut self, cpu_ns: Option<u64>) {
        if let Some(cpu_ns) = cpu_ns {
            self.spent_ns = self.spent_ns.saturating_add(cpu_ns);
            self.samples = self.samples.saturating_add(1);
        }
    }

    /// The sensor is running at `now_ns`.
    pub(super) fn round(&mut self, now_ns: u64) {
        if let Some(last) = self.last_round_ns.replace(now_ns) {
            self.watched_ns = self.watched_ns.saturating_add(now_ns.saturating_sub(last));
        }
    }

    /// The sensor stopped: the time until it runs again is not its own.
    pub(super) fn pause(&mut self) {
        self.last_round_ns = None;
    }

    pub(super) fn verdict(&self) -> CostVerdict {
        let Some(admitted) = self.admitted_ns_per_s else {
            return CostVerdict::Unbudgeted;
        };
        if self.samples < MIN_SAMPLES || self.watched_ns < MIN_WATCHED_NS {
            return CostVerdict::Unmeasured;
        }
        let spent = u128::from(self.spent_ns) * 1_000_000_000;
        if spent > u128::from(admitted) * u128::from(self.watched_ns) {
            CostVerdict::Exceeded
        } else {
            CostVerdict::Within
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `samples` of `each` nanoseconds, one second apart, against 1000 ns per second.
    fn watched(samples: u64, each: Option<u64>) -> CostVerdict {
        let mut account = CostAccount {
            admitted_ns_per_s: Some(1_000),
            ..CostAccount::default()
        };
        for second in 0..samples {
            account.round(second * 1_000_000_000);
            account.add(each);
        }
        account.verdict()
    }

    #[test]
    fn missing_below_equal_and_over_the_admitted_cost() {
        assert_eq!(watched(61, None), CostVerdict::Unmeasured);
        assert_eq!(watched(30, Some(5_000)), CostVerdict::Unmeasured);
        assert_eq!(watched(61, Some(500)), CostVerdict::Within);
        // 61 samples over 60 seconds: 60000 ns is exactly the admitted figure.
        let mut equal = CostAccount {
            admitted_ns_per_s: Some(1_000),
            ..CostAccount::default()
        };
        for second in 0..61 {
            equal.round(second * 1_000_000_000);
        }
        for _ in 0..6 {
            equal.add(Some(10_000));
        }
        assert_eq!(equal.verdict(), CostVerdict::Within);
        equal.add(Some(1));
        assert_eq!(equal.verdict(), CostVerdict::Exceeded);
    }

    #[test]
    fn time_stopped_is_not_counted_as_running() {
        let mut account = CostAccount {
            admitted_ns_per_s: Some(1_000),
            ..CostAccount::default()
        };
        account.round(0);
        account.pause();
        account.round(3_600_000_000_000);
        for _ in 0..5 {
            account.add(Some(1));
        }
        assert_eq!(account.verdict(), CostVerdict::Unmeasured);
    }
}
