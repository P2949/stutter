use super::*;

/// A candidate against a baseline, each a late-event count over its own number of samples, with a score that says
/// the candidate is much better.
fn judged(baseline: (u64, u64), candidate: (u64, u64)) -> ExperimentResult {
    let window = |total, (late, samples): (u64, u64)| {
        let mut window = score(total, 12.0, late);
        window.scored_samples = samples;
        window
    };
    let signals = |window: &WindowScore, late| ObjectiveSignals {
        foreground_over_5ms: Some(late),
        ..ObjectiveSignals::from_window_score(window)
    };
    // The same score per sample would hide the point: the candidate's is halved.
    let before = window(10 * baseline.1, baseline);
    let after = window(5 * candidate.1, candidate);
    compare(
        ObjectiveKind::DesktopInteractivity,
        &before,
        &after,
        &signals(&before, baseline.0),
        &signals(&after, candidate.0),
    )
}

/// A52-07: one late event fewer is not an improvement, and the objective's own rate calls neither direction a change.
/// A rise is still reverted by the score's guard, which tolerates none: that veto is kept.
#[test]
fn a_difference_within_the_counts_noise_earns_nothing() {
    for (baseline, candidate) in [
        ((1, 1_000), (0, 1_000)),
        ((3, 1_000), (0, 1_000)),
        ((10, 1_000), (7, 1_000)),
    ] {
        let result = judged(baseline, candidate);
        assert!(
            matches!(result, ExperimentResult::Inconclusive { .. }),
            "{baseline:?} {candidate:?}: {result:?}"
        );
    }
    // An unchanged rate is no improvement, however much better the score looks.
    assert!(matches!(
        judged((2, 100), (20, 1_000)),
        ExperimentResult::Inconclusive { .. }
    ));
    assert!(matches!(
        judged((0, 1_000), (1, 1_000)),
        ExperimentResult::Regressed { .. }
    ));
}

#[test]
fn a_change_beyond_the_noise_is_judged_over_unequal_durations() {
    assert!(matches!(
        judged((100, 1_000), (20, 2_000)),
        ExperimentResult::Improved { .. }
    ));
    assert!(matches!(
        judged((20, 2_000), (100, 1_000)),
        ExperimentResult::Regressed { .. }
    ));
    assert!(matches!(
        judged((0, 1_000), (40, 1_000)),
        ExperimentResult::Regressed { .. }
    ));
}

#[test]
fn a_significant_fall_from_fewer_events_than_the_floor_is_not_an_improvement() {
    assert!(!matches!(
        judged((2, 4), (0, 1_000)),
        ExperimentResult::Improved { .. }
    ));
}
