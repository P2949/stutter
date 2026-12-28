//! Frame threshold counts as rates, so runs of different length compare fairly.

/// Frames over a threshold per thousand frames. A run with no frames has no rate (not finite, so callers leave it out)
/// rather than a rate of zero.
pub(super) fn rate_per_thousand(over: u64, frames: usize) -> f64 {
    if frames == 0 {
        f64::NAN
    } else {
        over as f64 * 1000.0 / frames as f64
    }
}

/// Whether the runs cannot be compared: a frame tail measured in some and lost in others cannot veto, and runs of
/// another scenario, workload or route are no baseline. Adds the warning for the former.
pub(super) fn incomparable_evidence(
    warnings: &mut Vec<String>,
    tails: impl IntoIterator<Item = f64>,
) -> bool {
    let measured = tails.into_iter().map(|ms| ms > 0.0).collect::<Vec<_>>();
    let lost = measured.contains(&true) && measured.contains(&false);
    if lost {
        warnings.push(
            "some runs have frame data and others none; recommendation requires retest".to_owned(),
        );
    }
    lost || warnings
        .iter()
        .any(|warning| warning.starts_with("scenario-mismatch"))
}

#[cfg(test)]
mod tests {
    use super::rate_per_thousand;

    #[test]
    fn a_longer_baseline_is_compared_by_rate_and_a_frameless_one_has_none() {
        assert_eq!(rate_per_thousand(10, 1_000), 10.0);
        assert_eq!(rate_per_thousand(20, 2_000), 10.0);
        assert!(rate_per_thousand(0, 0).is_nan());
    }
}
