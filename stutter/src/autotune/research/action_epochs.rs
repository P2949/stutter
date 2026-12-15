//! The measurement epochs of an action study (PLAN G5). An action's effect is the runnable latency *while it was applied*,
//! so the population a pair compares is cut from the attempt's own per-interval record at the times the gate's receipt
//! says the action was held (applied, until its restoration was accepted), never taken from the whole attempt, where the
//! time before the apply and after the restoration would dilute or invent the effect. The Off attempt has no action, so
//! it is read over the same offsets from its own start: what the same stretch of the scene looked like without one.
//!
//! The resident runtime keeps one `Epoch` per interval event (bounded; a window that outgrew the bound says so and no
//! pair is derived from it). The sealing step and the independent replay both cut the windows with the functions here, so
//! a recorded window that is not exactly what its attempt's epochs and receipt give is refused.

use serde::{Deserialize, Serialize};

use crate::metrics::{LatencyHistogram, LatencyHistogramBucket};

/// How far an epoch's placement in wall time may be off: the whole-second stamp it was observed at truncates, so its
/// wall time is known only to a second. Epochs this close to an edge of a measured stretch are boundary intervals.
pub const UNCERTAINTY_MS: u64 = 1_000;
/// The most epochs one attempt keeps (an hour of one-second intervals and more); beyond it the window is marked truncated.
pub const MAX_EPOCHS: usize = 8_192;

/// The target game's runnable-delay population of one interval event, in the canonical bucket layout (counts only).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Epoch {
    /// Unix seconds at which the runtime observed the interval.
    pub unix: u64,
    /// The source's own monotonic milliseconds of the interval (`IntervalRecord::elapsed_ms`), zero where the source
    /// stated none.
    #[serde(default)]
    pub source_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduler_timing: Option<crate::metrics::source_clock::SchedulerTiming>,
    pub events: u64,
    pub max_ns: u64,
    pub counts: Vec<u64>,
}

/// A bounded mapping from one monitor generation's elapsed monotonic time into realtime. The mapping exists only while
/// every origin/capture bracket supports the same clock offset.
pub(crate) struct SourceClockMap {
    anchor: crate::metrics::source_clock::MonitorClockAnchor,
    offset_low: i128,
    offset_high: i128,
}

impl SourceClockMap {
    pub(crate) fn from_timings<'a>(
        timings: impl IntoIterator<Item = &'a crate::metrics::source_clock::SchedulerTiming>,
    ) -> Option<Self> {
        let mut anchor = None;
        let mut offset = None::<(i128, i128)>;
        for timing in timings {
            if !timing.valid() || anchor.as_ref().is_some_and(|known| known != &timing.anchor) {
                return None;
            }
            anchor = Some(timing.anchor.clone());
            for bracket in [timing.anchor.origin, timing.capture] {
                let (low, high) = bracket.realtime_offset_range()?;
                offset = Some(match offset {
                    None => (low, high),
                    Some((old_low, old_high)) => (old_low.max(low), old_high.min(high)),
                });
                if offset.is_some_and(|(low, high)| low > high) {
                    return None;
                }
            }
        }
        let (offset_low, offset_high) = offset?;
        Some(Self {
            anchor: anchor?,
            offset_low,
            offset_high,
        })
    }

    pub(crate) fn with_gate_boundaries(
        mut self,
        boundaries: &[crate::metrics::source_clock::ClockBracket],
    ) -> Option<Self> {
        for boundary in boundaries {
            if !self.anchor.same_continuous_domain(*boundary) {
                return None;
            }
            let (low, high) = boundary.realtime_offset_range()?;
            self.offset_low = self.offset_low.max(low);
            self.offset_high = self.offset_high.min(high);
            if self.offset_low > self.offset_high {
                return None;
            }
        }
        Some(self)
    }

    fn source_range(&self, source_ms: u64) -> Option<(i128, i128)> {
        let elapsed = i128::from(source_ms).checked_mul(1_000_000)?;
        Some((
            i128::from(self.anchor.origin.monotonic_before_ns).checked_add(elapsed)?,
            i128::from(self.anchor.origin.monotonic_after_ns).checked_add(elapsed)?,
        ))
    }

    /// True only when a millisecond-stamped point is wholly inside the requested wall-clock
    /// interval after accounting for source timestamp truncation and the measured clock bracket.
    /// It is further widened by the source's own stated bound on its mapping (Audit 34 section 4): a point is
    /// placed in a phase only if it lies there wherever in that bound it truly happened.
    pub(crate) fn timestamp_inside_within(
        &self,
        source_ms: u64,
        source_bound_ns: u64,
        from: u64,
        to: u64,
    ) -> bool {
        let Some((low, high)) = self.source_range(source_ms) else {
            return false;
        };
        let precision = 1_000_000i128 + i128::from(source_bound_ns);
        low + self.offset_low - precision >= i128::from(from) * 1_000_000_000
            && high + self.offset_high + precision < i128::from(to) * 1_000_000_000
    }

    pub(crate) fn anchor(&self) -> &crate::metrics::source_clock::MonitorClockAnchor {
        &self.anchor
    }

    /// True only when the interval is wholly inside the range even at the least favorable clock bracket and receipt-second
    /// truncation. The first epoch of an attempt has no known start and cannot call this successfully.
    pub(crate) fn interval_inside(
        &self,
        source_start_ms: u64,
        source_end_ms: u64,
        from: u64,
        to: u64,
    ) -> bool {
        let (Some((start_low, _)), Some((_, end_high))) = (
            self.source_range(source_start_ms),
            self.source_range(source_end_ms),
        ) else {
            return false;
        };
        start_low + self.offset_low - i128::from(UNCERTAINTY_MS) * 1_000_000
            >= i128::from(from) * 1_000_000_000
            && end_high + self.offset_high + i128::from(UNCERTAINTY_MS) * 1_000_000
                < (i128::from(to) + 1) * 1_000_000_000
    }

    /// True only when the histogram's own earliest wakeup and latest switch-in, both on the monotonic clock, lie wholly
    /// inside the range at the least favorable clock bracket. An interval whose samples began before the phase or ended
    /// after it contaminates a phase-specific population even when its adjacent source stamps look inside.
    pub(crate) fn span_inside(
        &self,
        span: crate::metrics::source_clock::SchedulerSpan,
        from: u64,
        to: u64,
    ) -> bool {
        let slack = i128::from(UNCERTAINTY_MS) * 1_000_000;
        span.wakeup_ns <= span.switch_ns
            && i128::from(span.wakeup_ns) + self.offset_low - slack
                >= i128::from(from) * 1_000_000_000
            && i128::from(span.switch_ns) + self.offset_high + slack
                < (i128::from(to) + 1) * 1_000_000_000
    }

    /// True only when a kernel-stamped point (`bpf_ktime_get_ns`, the monotonic clock the scheduler spans are on) lies wholly
    /// inside the range at the least favorable clock bracket. A zero stamp is no source time at all and is never inside.
    pub(crate) fn monotonic_inside(&self, timestamp_ns: u64, from: u64, to: u64) -> bool {
        // A kernel stamp has nanosecond precision, so only the measured clock bracket bounds where it falls in wall time;
        // the caller's own whole-second edge allowance already applies to `from` and `to`.
        timestamp_ns != 0
            && i128::from(timestamp_ns) + self.offset_low >= i128::from(from) * 1_000_000_000
            && i128::from(timestamp_ns) + self.offset_high < i128::from(to) * 1_000_000_000
    }
}

#[cfg(test)]
pub(crate) fn fixture_timing(source_ms: u64) -> crate::metrics::source_clock::SchedulerTiming {
    fixture_timing_at(source_ms, 1)
}

#[cfg(test)]
pub(crate) fn fixture_timing_at(
    source_ms: u64,
    unix_origin: u64,
) -> crate::metrics::source_clock::SchedulerTiming {
    use crate::metrics::source_clock::{
        ClockBracket, MonitorClockAnchor, SchedulerSpan, SchedulerTiming,
    };
    let origin = ClockBracket {
        monotonic_before_ns: 1_000_000_000,
        boottime_ns: 1_000_000_022,
        realtime_ns: unix_origin * 1_000_000_000,
        monotonic_after_ns: 1_000_000_000,
    };
    let source = origin.monotonic_before_ns + source_ms * 1_000_000;
    SchedulerTiming {
        anchor: MonitorClockAnchor {
            boot_id: "00000000-0000-0000-0000-000000000001".into(),
            origin,
        },
        capture: ClockBracket {
            monotonic_before_ns: source + 1_000_000,
            boottime_ns: source + 1_000_022,
            realtime_ns: source + 1_000_000 + (unix_origin - 1) * 1_000_000_000,
            monotonic_after_ns: source + 1_000_000,
        },
        span: SchedulerSpan {
            wakeup_ns: source + 300_000,
            switch_ns: source + 500_000,
        },
    }
}

/// The sum of the epochs lying wholly inside `[from, to]`, as a canonical population: its buckets, its maximum and its
/// events. Each epoch is placed by the source's own clock: it holds what happened from the previous interval's source
/// time to its own, mapped to realtime using the monitor origin and the intersection of measured realtime/monotonic
/// brackets. Delivery timestamps are not used to calibrate the mapping, so a common delay cannot shift the population.
/// One straddling an edge, and the first (whose start is unknown), is left out. `None` when an epoch lacks a valid source
/// clock, clock mappings disagree, or a counted epoch is not canonical.
pub fn population(
    epochs: &[Epoch],
    from: u64,
    to: u64,
) -> Option<(Vec<LatencyHistogramBucket>, u64, u64)> {
    population_with_gate_boundaries(epochs, from, to, &[])
}

/// As `population`, also requiring every scheduler sample and gate boundary to share one measured clock mapping.
pub(crate) fn population_with_gate_boundaries(
    epochs: &[Epoch],
    from: u64,
    to: u64,
    boundaries: &[crate::metrics::source_clock::ClockBracket],
) -> Option<(Vec<LatencyHistogramBucket>, u64, u64)> {
    let mut buckets = LatencyHistogram::new().snapshot();
    if epochs.iter().any(|epoch| epoch.source_ms == 0)
        || epochs
            .windows(2)
            .any(|pair| pair[1].source_ms <= pair[0].source_ms)
    {
        return None;
    }
    let timings = epochs
        .iter()
        .map(|epoch| epoch.scheduler_timing.as_ref())
        .collect::<Option<Vec<_>>>();
    let timings = timings?;
    for (epoch, timing) in epochs.iter().zip(&timings) {
        let latest_source_ns = i128::from(timing.anchor.origin.monotonic_after_ns)
            .checked_add(i128::from(epoch.source_ms).checked_mul(1_000_000)?)?;
        if latest_source_ns > i128::from(timing.capture.monotonic_before_ns) {
            return None;
        }
    }
    let mapping = SourceClockMap::from_timings(timings.iter().copied());
    let mapping = mapping?;
    let mapping = mapping.with_gate_boundaries(boundaries);
    let mapping = mapping?;
    let (mut max_ns, mut events) = (0u64, 0u64);
    let inside = epochs
        .windows(2)
        .zip(timings.iter().skip(1))
        .filter(|(pair, timing)| {
            mapping.interval_inside(pair[0].source_ms, pair[1].source_ms, from, to)
                && mapping.span_inside(timing.span, from, to)
        })
        .map(|(pair, _)| &pair[1]);
    for epoch in inside {
        if epoch.counts.len() != buckets.len() {
            return None;
        }
        for (bucket, count) in buckets.iter_mut().zip(&epoch.counts) {
            bucket.count = bucket.count.saturating_add(*count);
        }
        max_ns = max_ns.max(epoch.max_ns);
        events = events.saturating_add(epoch.events);
    }
    Some((buckets, max_ns, events))
}

/// The gate's measured apply and settled samples, both required to place a treated population in its clock generation.
pub(crate) fn gate_clock_boundaries(
    receipt: &serde_json::Value,
) -> Option<Vec<crate::metrics::source_clock::ClockBracket>> {
    use crate::metrics::source_clock::ClockBracket;
    let applied: ClockBracket =
        serde_json::from_value(receipt.get("applied_clock")?.clone()).ok()?;
    let settled: ClockBracket =
        serde_json::from_value(receipt.get("settled_clock")?.clone()).ok()?;
    if receipt["applied_unix"].as_u64()? != applied.realtime_ns / 1_000_000_000
        || receipt["settled_unix"].as_u64()? != settled.realtime_ns / 1_000_000_000
        || applied.monotonic_before_ns > applied.monotonic_after_ns
        || settled.monotonic_before_ns > settled.monotonic_after_ns
        || applied.monotonic_after_ns > settled.monotonic_before_ns
    {
        return None;
    }
    let mut boundaries = vec![applied];
    let ordered = |left: ClockBracket, right: ClockBracket| {
        left.monotonic_before_ns <= right.monotonic_before_ns
            && left.monotonic_after_ns <= right.monotonic_after_ns
    };
    match (
        receipt["measure_from_unix"].as_u64(),
        receipt["measure_until_unix"].as_u64(),
    ) {
        (None, None) => {}
        (Some(from), Some(until)) if from < until => {
            let crossing = |name: &str, second: u64| -> Option<[ClockBracket; 2]> {
                let pair: [ClockBracket; 2] =
                    serde_json::from_value(receipt.get(name)?.clone()).ok()?;
                let boundary = u128::from(second).checked_mul(1_000_000_000)?;
                (u128::from(pair[0].realtime_ns) <= boundary
                    && boundary <= u128::from(pair[1].realtime_ns)
                    && pair[0].monotonic_before_ns <= pair[0].monotonic_after_ns
                    && pair[0].monotonic_after_ns <= pair[1].monotonic_before_ns
                    && pair[1].monotonic_before_ns <= pair[1].monotonic_after_ns)
                    .then_some(pair)
            };
            let start = crossing("measure_from_clock", from)?;
            let end = crossing("measure_until_clock", until)?;
            if !ordered(applied, start[0])
                || !ordered(start[1], end[0])
                || !ordered(end[1], settled)
            {
                return None;
            }
            boundaries.extend(start);
            boundaries.extend(end);
        }
        _ => return None,
    }
    boundaries.push(settled);
    Some(boundaries)
}

/// The seconds the action's effect is measured over: the controller's own scored window (after washout, until its
/// decision), within the time the receipt shows the action held. Without the controller's window there is none: the whole
/// applied-to-restored stretch also holds washout and rollback, which are not measurement.
pub fn treated_interval(receipt: &serde_json::Value) -> Option<(u64, u64)> {
    let from = receipt["applied_unix"]
        .as_u64()?
        .max(receipt["measure_from_unix"].as_u64()?);
    let until = receipt["settled_unix"]
        .as_u64()?
        .min(receipt["measure_until_unix"].as_u64()?);
    (from < until).then_some((from, until))
}

/// The On attempt's treated interval and the Off attempt's same offsets from its own start.
pub fn pair_ranges(
    treated: (u64, u64),
    on_started: u64,
    off_started: u64,
) -> ((u64, u64), (u64, u64)) {
    let offset = treated.0.saturating_sub(on_started);
    let length = treated.1 - treated.0;
    (
        treated,
        (off_started + offset, off_started + offset + length),
    )
}

/// Whether every window of the sealed latency `record` is exactly what its attempt's own epochs (from the raw `windows`
/// record) and the gate's `receipts` give: the same start, end, population, maximum, loss and target identity. A summary that differs from
/// its raw source, or whose attempt kept no epochs, is refused.
pub fn record_matches_epochs(
    record: &serde_json::Value,
    windows: &serde_json::Value,
    receipts: &serde_json::Value,
    processes: &[super::child_verify::AttemptProcess],
) -> Result<(), &'static str> {
    const WHY: &str = "ActionWindowsNotFromTheEpochs";
    let pairs = record["pairs"].as_array().ok_or(WHY)?;
    let windows = windows.as_array().ok_or(WHY)?;
    let receipts = receipts.as_array().ok_or(WHY)?;
    // Exactly one raw window per attempt process: a duplicate would let the first hide the second, so it is no window.
    let raw_of = |process: &super::child_verify::AttemptProcess| {
        let mut matching = windows.iter().filter(|w| {
            w["attempt"].as_u64() == Some(u64::from(process.slot))
                && w["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && w["start_ticks"].as_u64() == Some(process.start_ticks)
        });
        let first = matching.next()?;
        matching.next().is_none().then_some(first)
    };
    let epochs_of = |process: &super::child_verify::AttemptProcess| -> Option<Vec<Epoch>> {
        let window = raw_of(process)?;
        if window["epochs_truncated"] == true {
            return None;
        }
        serde_json::from_value(window["epochs"].clone()).ok()
    };
    let process_of = |slot: &serde_json::Value| {
        processes
            .iter()
            .find(|p| u64::from(p.slot) == slot.as_u64().unwrap_or(u64::MAX))
    };
    for pair in pairs {
        let (Some(off), Some(on)) = (process_of(&pair["off_slot"]), process_of(&pair["on_slot"]))
        else {
            return Err(WHY);
        };
        let on_receipt = receipts
            .iter()
            .find(|receipt| {
                receipt["pid"].as_u64() == Some(u64::from(on.pid.as_u32()))
                    && receipt["start_ticks"].as_u64() == Some(on.start_ticks)
            })
            .ok_or(WHY)?;
        let Some(gate_boundaries) = gate_clock_boundaries(on_receipt) else {
            #[cfg(test)]
            eprintln!("action receipt boundaries invalid: {on_receipt}");
            return Err(WHY);
        };
        let Some(treated) = treated_interval(on_receipt) else {
            #[cfg(test)]
            eprintln!("action treated interval invalid: {on_receipt}");
            return Err(WHY);
        };
        let (on_range, off_range) = pair_ranges(treated, on.started_unix, off.started_unix);
        for (process, range, window) in
            [(off, off_range, &pair["off"]), (on, on_range, &pair["on"])]
        {
            let epochs = epochs_of(process).ok_or(WHY)?;
            let population = if process.slot == on.slot {
                population_with_gate_boundaries(&epochs, range.0, range.1, &gate_boundaries)
            } else {
                population(&epochs, range.0, range.1)
            };
            let Some((buckets, max_ns, _)) = population else {
                return Err(WHY);
            };
            let raw = raw_of(process).ok_or(WHY)?;
            let (Some(lost), Some(invalid), Some(target_changed)) = (
                raw["lost_events"].as_u64(),
                raw["invalid_intervals"].as_u64(),
                raw["target_changed"].as_bool(),
            ) else {
                return Err(WHY);
            };
            if window["lost"].as_u64() != Some(lost.saturating_add(invalid))
                || window["same_target"].as_bool() != Some(!target_changed)
            {
                return Err(WHY);
            }
            if window["start_unix"].as_u64() != Some(range.0)
                || window["end_unix"].as_u64() != Some(range.1)
                || window["max_ns"].as_u64() != Some(max_ns)
                || window["histogram"] != serde_json::to_value(&buckets).map_err(|_| WHY)?
            {
                return Err(WHY);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "action_epochs_tests.rs"]
mod tests;
