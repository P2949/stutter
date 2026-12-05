//! Scheduler sample bounds in the kernel monotonic domain.

use std::time::Instant;

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerSpan {
    /// Earliest wakeup of any sample in this histogram.
    pub wakeup_ns: u64,
    /// Latest switch-in of any sample in this histogram.
    pub switch_ns: u64,
}

impl SchedulerSpan {
    pub(super) fn from_sample(event: &stutter_common::SchedulerEvent) -> Option<Self> {
        (event.wakeup_ns > 0
            && event.switch_ns.checked_sub(event.wakeup_ns) == Some(event.latency_ns))
        .then_some(Self {
            wakeup_ns: event.wakeup_ns,
            switch_ns: event.switch_ns,
        })
    }

    pub(crate) fn union(self, other: Self) -> Self {
        Self {
            wakeup_ns: self.wakeup_ns.min(other.wakeup_ns),
            switch_ns: self.switch_ns.max(other.switch_ns),
        }
    }
}

/// A boottime read bracketed by two monotonic reads from the same clock namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClockBracket {
    pub monotonic_before_ns: u64,
    pub boottime_ns: u64,
    /// Realtime sampled between the two monotonic reads.
    #[serde(default)]
    pub realtime_ns: u64,
    pub monotonic_after_ns: u64,
}

impl ClockBracket {
    pub(crate) fn sample() -> Option<Self> {
        let before = crate::syscall::clock_gettime_ns(libc::CLOCK_MONOTONIC).ok()?;
        Self::after(before)
    }

    fn after(before: u64) -> Option<Self> {
        let boot = crate::syscall::clock_gettime_ns(libc::CLOCK_BOOTTIME).ok()?;
        let realtime = crate::syscall::clock_gettime_ns(libc::CLOCK_REALTIME).ok()?;
        let after = crate::syscall::clock_gettime_ns(libc::CLOCK_MONOTONIC).ok()?;
        (before > 0 && before <= after).then_some(Self {
            monotonic_before_ns: before,
            boottime_ns: boot,
            realtime_ns: realtime,
            monotonic_after_ns: after,
        })
    }

    fn offset_range(self) -> Option<(i128, i128)> {
        if self.monotonic_before_ns == 0 || self.monotonic_before_ns > self.monotonic_after_ns {
            return None;
        }
        let boot = i128::from(self.boottime_ns);
        Some((
            boot - i128::from(self.monotonic_after_ns),
            boot - i128::from(self.monotonic_before_ns),
        ))
    }

    /// The possible realtime-minus-monotonic offsets for the realtime read inside this monotonic bracket.
    pub(crate) fn realtime_offset_range(self) -> Option<(i128, i128)> {
        if self.realtime_ns == 0
            || self.monotonic_before_ns == 0
            || self.monotonic_before_ns > self.monotonic_after_ns
        {
            return None;
        }
        let realtime = i128::from(self.realtime_ns);
        Some((
            realtime - i128::from(self.monotonic_after_ns),
            realtime - i128::from(self.monotonic_before_ns),
        ))
    }
}

/// The Unix boot and the monotonic bracket around the monitor's `Instant` origin identify its generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MonitorClockAnchor {
    pub boot_id: String,
    pub origin: ClockBracket,
}

impl MonitorClockAnchor {
    pub(crate) fn start() -> (Instant, Option<Self>) {
        let before = crate::syscall::clock_gettime_ns(libc::CLOCK_MONOTONIC);
        let started = Instant::now();
        let origin = before.ok().and_then(ClockBracket::after);
        let anchor = (|| {
            // BPF timestamps use the initial time namespace. An offset on either
            // userspace clock removes the comparison with the kernel's samples.
            let offsets = std::fs::read_to_string("/proc/self/timens_offsets").ok()?;
            if !["monotonic", "boottime"].iter().all(|clock| {
                offsets.lines().any(|line| {
                    let mut fields = line.split_whitespace();
                    fields.next() == Some(*clock)
                        && fields.next() == Some("0")
                        && fields.next() == Some("0")
                        && fields.next().is_none()
                })
            }) {
                return None;
            }
            Some(Self {
                boot_id: stutter_core::boot::current_boot_id().ok()?,
                origin: origin?,
            })
        })();
        (started, anchor)
    }

    pub(crate) fn capture(&self) -> Option<ClockBracket> {
        let capture = ClockBracket::sample()?;
        self.same_continuous_domain(capture).then_some(capture)
    }

    pub(crate) fn same_continuous_domain(&self, capture: ClockBracket) -> bool {
        if !stutter_core::boot::valid_boot_id(&self.boot_id)
            || capture.monotonic_before_ns < self.origin.monotonic_after_ns
        {
            return false;
        }
        let (Some((origin_min, origin_max)), Some((capture_min, capture_max))) =
            (self.origin.offset_range(), capture.offset_range())
        else {
            return false;
        };
        origin_min <= capture_max && capture_min <= origin_max
    }
}

/// Raw scheduler bounds and monitor clock evidence for a single interval histogram.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerTiming {
    pub anchor: MonitorClockAnchor,
    pub capture: ClockBracket,
    pub span: SchedulerSpan,
}

impl SchedulerTiming {
    pub(crate) fn for_records<'a>(
        records: impl IntoIterator<Item = &'a super::IntervalRecord>,
    ) -> Option<Self> {
        let mut records = records.into_iter().filter(|record| record.samples != 0);
        let mut combined = records.next()?.scheduler_timing.clone()?;
        if !combined.valid() {
            return None;
        }
        for record in records {
            let timing = record.scheduler_timing.as_ref()?;
            if !timing.valid()
                || timing.anchor != combined.anchor
                || timing.capture != combined.capture
            {
                return None;
            }
            combined.span = combined.span.union(timing.span);
        }
        Some(combined)
    }

    pub(crate) fn valid(&self) -> bool {
        self.anchor.same_continuous_domain(self.capture)
            && self.span.wakeup_ns >= self.anchor.origin.monotonic_after_ns
            && self.span.wakeup_ns <= self.span.switch_ns
            && self.span.switch_ns <= self.capture.monotonic_before_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_ranges_reject_suspend_and_foreign_capture_time() {
        let bracket = |before, boot, realtime, after| ClockBracket {
            monotonic_before_ns: before,
            boottime_ns: boot,
            realtime_ns: realtime,
            monotonic_after_ns: after,
        };
        let mut witness = SchedulerTiming {
            anchor: MonitorClockAnchor {
                boot_id: "00000000-0000-0000-0000-000000000001".into(),
                origin: bracket(100, 122, 1_000_000_102, 104),
            },
            capture: bracket(500, 522, 1_000_000_502, 504),
            span: SchedulerSpan {
                wakeup_ns: 150,
                switch_ns: 400,
            },
        };
        assert!(witness.valid());
        witness.capture.boottime_ns += 100;
        assert!(!witness.valid());
        witness.capture.boottime_ns -= 100;
        witness.span.switch_ns = 501;
        assert!(!witness.valid());
        witness.span.switch_ns = 400;
        witness.span.wakeup_ns = 103;
        assert!(!witness.valid());
    }
    #[test]
    fn interval_records_keep_kernel_sample_bounds_instead_of_delivery_time() {
        use std::collections::BTreeMap;

        let mut tasks = super::super::TaskStatsMap::new();
        let task = stutter_core::ids::Tid::new(1);
        let mut stats = super::super::TaskStats::new(task.as_u32(), "fixture".into(), 0);
        let mut sample = stutter_common::SchedulerEvent {
            kind: stutter_common::EVENT_RUNNABLE_LATENCY,
            tid: task.as_u32(),
            cpu: 0,
            wakeup_target_cpu: 0,
            prio: 120,
            waker_tid: 0,
            target_pending_wakeups: 0,
            observed_runnable_depth: 0,
            maj_flt: 0,
            min_flt: 0,
            wakeup_ns: 150,
            switch_ns: 170,
            latency_ns: 20,
            comm: [0; 16],
            switch_prev_pid: 0,
            _pad0: 0,
            switch_prev_state: 0,
        };
        stats.record(&sample, u64::MAX, 75_000, None);
        sample.wakeup_ns = 120;
        sample.switch_ns = 140;
        stats.record(&sample, u64::MAX, 80_000, None);
        tasks.insert(task, stats);
        let export = |tasks: &mut super::super::TaskStatsMap| {
            super::super::collect_interval_summaries_labeled(
                "fixture",
                tasks,
                100_000,
                &Default::default(),
                None,
                None,
                &mut BTreeMap::new(),
            )
        };
        let row = export(&mut tasks).remove(0);
        assert_eq!(
            row.scheduler_span,
            Some(SchedulerSpan {
                wakeup_ns: 120,
                switch_ns: 170
            })
        );
        assert_eq!(row.samples, 2);

        let stats = tasks.get_mut(&task).unwrap();
        stats.record(&sample, u64::MAX, 105_000, None);
        sample.wakeup_ns = 0;
        stats.record(&sample, u64::MAX, 108_000, None);
        assert_eq!(export(&mut tasks)[0].scheduler_span, None);
    }
    #[test]
    fn only_a_complete_generation_can_witness_the_combined_population() {
        let timing = SchedulerTiming {
            anchor: MonitorClockAnchor {
                boot_id: "00000000-0000-0000-0000-000000000001".into(),
                origin: ClockBracket {
                    monotonic_before_ns: 100,
                    boottime_ns: 122,
                    realtime_ns: 1_000_000_102,
                    monotonic_after_ns: 104,
                },
            },
            capture: ClockBracket {
                monotonic_before_ns: 500,
                boottime_ns: 522,
                realtime_ns: 1_000_000_502,
                monotonic_after_ns: 504,
            },
            span: SchedulerSpan {
                wakeup_ns: 200,
                switch_ns: 400,
            },
        };
        let row = |timing| super::super::IntervalRecord {
            samples: 1,
            scheduler_timing: timing,
            ..Default::default()
        };
        let first = row(Some(timing.clone()));
        let mut second = timing;
        second.span.wakeup_ns = 175;
        second.span.switch_ns = 420;
        assert_eq!(
            SchedulerTiming::for_records([&first, &row(Some(second.clone()))])
                .unwrap()
                .span,
            SchedulerSpan {
                wakeup_ns: 175,
                switch_ns: 420
            }
        );
        second.anchor.origin.monotonic_before_ns = 101;
        assert!(SchedulerTiming::for_records([&first, &row(Some(second))]).is_none());
        assert!(SchedulerTiming::for_records([&first, &row(None)]).is_none());
    }
}
