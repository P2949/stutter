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
/// How many deliveries must agree (to within `UNCERTAINTY_MS`) on the least delayed one for the clock to be calibrated.
const MIN_CALIBRATION_EPOCHS: usize = 3;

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
    pub events: u64,
    pub max_ns: u64,
    pub counts: Vec<u64>,
}

/// The sum of the epochs lying wholly inside `[from, to]`, as a canonical population: its buckets, its maximum and its
/// events. Each epoch is placed by the source's own clock: it holds what happened from the previous interval's source
/// time to its own, mapped to wall time by the least delayed delivery of the window. One straddling an edge, and the
/// first (whose start is unknown), is left out. `None` when any epoch states no source time (arrival order alone says
/// nothing of when its events happened), when either clock goes back, or when a counted epoch is not canonical.
pub fn population(
    epochs: &[Epoch],
    from: u64,
    to: u64,
) -> Option<(Vec<LatencyHistogramBucket>, u64, u64)> {
    let mut buckets = LatencyHistogram::new().snapshot();
    if epochs.iter().any(|epoch| epoch.source_ms == 0)
        || epochs
            .windows(2)
            .any(|pair| pair[1].unix < pair[0].unix || pair[1].source_ms <= pair[0].source_ms)
    {
        return None;
    }
    // Wall time minus source time is smallest for the delivery that waited least.
    let offsets: Vec<i128> = epochs
        .iter()
        .map(|epoch| i128::from(epoch.unix) * 1_000 - i128::from(epoch.source_ms))
        .collect();
    let relation = *offsets.iter().min()?;
    // The least delay is calibrated only if several deliveries agree on it: one lone fast delivery may be a fluke of the
    // whole-second stamp, and a clock whose deliveries never agree is not one this places events by.
    if offsets.len() >= MIN_CALIBRATION_EPOCHS
        && offsets
            .iter()
            .filter(|offset| **offset - relation < i128::from(UNCERTAINTY_MS))
            .count()
            < MIN_CALIBRATION_EPOCHS
    {
        return None;
    }
    let at = |source_ms: u64| relation + i128::from(source_ms);
    let (mut max_ns, mut events) = (0u64, 0u64);
    let inside = epochs
        .windows(2)
        .filter(|pair| {
            // Whole seconds are stamped by truncation, so each edge is known only to within `UNCERTAINTY_MS`: an epoch whose
            // span comes that close to an edge of the stretch is a boundary interval and is left out.
            at(pair[0].source_ms) - i128::from(UNCERTAINTY_MS) >= i128::from(from) * 1_000
                && at(pair[1].source_ms) + i128::from(UNCERTAINTY_MS) < (i128::from(to) + 1) * 1_000
        })
        .map(|pair| &pair[1]);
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
/// record) and the gate's `receipts` give: the same start, end, population and maximum. A summary that differs from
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
    let epochs_of = |process: &super::child_verify::AttemptProcess| -> Option<Vec<Epoch>> {
        let window = windows.iter().find(|w| {
            w["attempt"].as_u64() == Some(u64::from(process.slot))
                && w["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
                && w["start_ticks"].as_u64() == Some(process.start_ticks)
        })?;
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
        let treated = receipts
            .iter()
            .find(|receipt| {
                receipt["pid"].as_u64() == Some(u64::from(on.pid.as_u32()))
                    && receipt["start_ticks"].as_u64() == Some(on.start_ticks)
            })
            .and_then(treated_interval)
            .ok_or(WHY)?;
        let (on_range, off_range) = pair_ranges(treated, on.started_unix, off.started_unix);
        for (process, range, window) in
            [(off, off_range, &pair["off"]), (on, on_range, &pair["on"])]
        {
            let epochs = epochs_of(process).ok_or(WHY)?;
            let (buckets, max_ns, _) = population(&epochs, range.0, range.1).ok_or(WHY)?;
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
