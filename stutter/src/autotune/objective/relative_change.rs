/// The symmetric relative-change verdict between a baseline and a candidate value where lower is
/// better. Compile throughput (elapsed time) and frame pacing (frame p99) both decide with it, and
/// the calibration campaigns apply this exact function, so each rule exists once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RelativeChange {
    Improved(f64),
    Regressed(f64),
    Inconclusive(f64),
}

pub fn classify_relative_change(
    baseline: f64,
    candidate: f64,
    threshold_percent: f64,
) -> RelativeChange {
    // No usable baseline or threshold means no verdict: a zero baseline would divide into NaN or infinity, and a
    // non-positive threshold would call an unchanged value a regression.
    if !(baseline.is_finite()
        && candidate.is_finite()
        && candidate >= 0.0
        && baseline > 0.0
        && threshold_percent.is_finite()
        && threshold_percent > 0.0)
    {
        return RelativeChange::Inconclusive(0.0);
    }
    let change_percent = (candidate - baseline) / baseline * 100.0;
    if !change_percent.is_finite() {
        return RelativeChange::Inconclusive(0.0);
    }
    if change_percent >= threshold_percent {
        RelativeChange::Regressed(change_percent)
    } else if -change_percent >= threshold_percent {
        RelativeChange::Improved(-change_percent)
    } else {
        RelativeChange::Inconclusive(change_percent)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unusable_baseline_or_threshold_gives_no_verdict() {
        for (baseline, candidate, threshold) in [
            (0.0, 5.0, 10.0),
            (f64::NAN, 5.0, 10.0),
            (10.0, f64::INFINITY, 10.0),
            (10.0, 10.0, 0.0),
            (10.0, 10.0, -1.0),
            (10.0, 10.0, f64::NAN),
            (10.0, -1.0, 10.0),
            (f64::MIN_POSITIVE, f64::MAX, 10.0),
        ] {
            assert_eq!(
                classify_relative_change(baseline, candidate, threshold),
                RelativeChange::Inconclusive(0.0),
                "{baseline} {candidate} {threshold}"
            );
        }
        assert!(matches!(
            classify_relative_change(100.0, 80.0, 10.0),
            RelativeChange::Improved(_)
        ));
        assert!(matches!(
            classify_relative_change(100.0, 120.0, 10.0),
            RelativeChange::Regressed(_)
        ));
    }
}
