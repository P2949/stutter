//! The history of a compile's finished work, kept sparsely enough that an hour of it stays small.

use serde::{Deserialize, Serialize};

/// The least time between two kept observations.
pub(super) const PROGRESS_SPACING_SECONDS: u64 = 10;
pub(super) const MAX_PROGRESS_SAMPLES: usize =
    (crate::autotune::research::pressure_control::owned_load::COMPILE_MAX_SECONDS
        / PROGRESS_SPACING_SECONDS) as usize
        + 3;

/// A cumulative completed-work observation in the same whole-second domain as action receipts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProgressSample {
    pub at_unix: u64,
    pub units: u64,
}

pub(super) fn observe_progress(
    progress: &mut Vec<ProgressSample>,
    valid: &mut bool,
    at_unix: u64,
    units: u64,
) {
    if let Some(last) = progress.last_mut() {
        if at_unix < last.at_unix || units < last.units {
            *valid = false;
            return;
        }
        if at_unix == last.at_unix {
            last.units = units;
            return;
        }
    }
    // The newest observation is replaced until it stands far enough from the one before it, so that all kept ones
    // but the newest are at least the spacing apart, whatever the cadence of looking.
    if let [.., previous, last] = progress.as_mut_slice()
        && last.at_unix - previous.at_unix < PROGRESS_SPACING_SECONDS
    {
        *last = ProgressSample { at_unix, units };
        return;
    }
    if progress.len() >= MAX_PROGRESS_SAMPLES {
        *valid = false;
        return;
    }
    progress.push(ProgressSample { at_unix, units });
}

/// One look at the running load. Once it has been seen to have ended there is no more work to watch, however long the
/// attempt goes on.
pub(super) fn sample(
    progress: &mut Vec<ProgressSample>,
    valid: &mut bool,
    ended: &mut Option<u64>,
    now: u64,
    units: u64,
    alive: bool,
) {
    if ended.is_some() {
        return;
    }
    observe_progress(progress, valid, now, units);
    if !alive {
        *ended = Some(now);
    }
}

/// Completed-work deltas whose full observation interval lies inside the supplied window.
pub(super) fn progress_inside(
    progress: &[ProgressSample],
    valid: bool,
    from: u64,
    until: u64,
) -> Option<(u64, u64)> {
    if !valid || from >= until || progress.len() < 2 {
        return None;
    }
    let mut units = 0u64;
    let mut seconds = 0u64;
    for pair in progress.windows(2) {
        let [before, after] = pair else { return None };
        if after.at_unix <= before.at_unix || after.units < before.units {
            return None;
        }
        if before.at_unix >= from && after.at_unix <= until {
            units = units.checked_add(after.units - before.units)?;
            seconds = seconds.checked_add(after.at_unix - before.at_unix)?;
        }
    }
    (seconds > 0).then_some((units, seconds))
}
