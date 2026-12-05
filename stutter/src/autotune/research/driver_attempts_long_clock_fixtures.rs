//! Deterministic source-clock bracket for synthetic long-session timing fixtures.

thread_local! {
    static ACTION_SAMPLE: std::cell::Cell<(Option<u64>, u8)> = const { std::cell::Cell::new((None, 0)) };
}

pub(super) fn action_gate_bracket(
    action_at: u64,
    hold_seconds: u64,
) -> crate::metrics::source_clock::ClockBracket {
    let index = ACTION_SAMPLE.with(|sample| {
        let (previous, count) = sample.get();
        if previous != Some(action_at) {
            sample.set((Some(action_at), 1));
            0
        } else {
            sample.set((Some(action_at), count + 1));
            usize::from(count)
        }
    });
    // Apply, observed crossing of measurement start, observed crossing of measurement end, settlement.
    let offset = [1, 11, hold_seconds.saturating_sub(9), hold_seconds + 1][index.min(3)];
    let unix = action_at + offset;
    let monotonic = 1_000_000_000 + (unix - 5_000) * 1_000_000_000;
    crate::metrics::source_clock::ClockBracket {
        monotonic_before_ns: monotonic,
        boottime_ns: monotonic + 22,
        realtime_ns: unix * 1_000_000_000,
        monotonic_after_ns: monotonic + 10,
    }
}

pub(super) fn fixture_scheduler_timing(
    source_ms: u64,
    unix_origin: u64,
) -> crate::metrics::source_clock::SchedulerTiming {
    use crate::metrics::source_clock::{
        ClockBracket, MonitorClockAnchor, SchedulerSpan, SchedulerTiming,
    };
    let monotonic = 1_000_000_000u64;
    let realtime = unix_origin * 1_000_000_000;
    let origin = ClockBracket {
        monotonic_before_ns: monotonic,
        boottime_ns: monotonic + 22,
        realtime_ns: realtime + 10,
        monotonic_after_ns: monotonic + 20,
    };
    let wakeup = origin.monotonic_after_ns + source_ms * 1_000_000;
    let capture = ClockBracket {
        monotonic_before_ns: wakeup + 100,
        boottime_ns: wakeup + 122,
        realtime_ns: realtime + source_ms * 1_000_000 + 110,
        monotonic_after_ns: wakeup + 120,
    };
    SchedulerTiming {
        anchor: MonitorClockAnchor {
            boot_id: "00000000-0000-0000-0000-000000000001".into(),
            origin,
        },
        capture,
        span: SchedulerSpan {
            wakeup_ns: wakeup,
            switch_ns: wakeup + 10,
        },
    }
}
