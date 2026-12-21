use super::*;

/// A baseline that could not read a guard channel, against a candidate that reports it adverse.
fn compare_guard(
    baseline_edit: impl Fn(&mut ObjectiveSignals),
    candidate_edit: impl Fn(&mut ObjectiveSignals),
) -> ExperimentResult {
    let baseline = score(1_000, 12.0, 4);
    let candidate = score(600, 12.0, 1);
    let mut baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let mut candidate_signals = ObjectiveSignals::from_window_score(&candidate);
    baseline_edit(&mut baseline_signals);
    candidate_edit(&mut candidate_signals);
    compare(
        ObjectiveKind::StutterScore,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    )
}

#[test]
fn an_adverse_candidate_guard_against_an_unreadable_baseline_is_inconclusive_not_an_improvement() {
    let unreadable = |_: &mut ObjectiveSignals| {};
    type Edit = fn(&mut ObjectiveSignals);
    let cases: [(&str, Edit); 4] = [
        ("thermal", |s| s.thermal_degraded = Some(true)),
        ("throttle", |s| s.thermal_throttle_count = Some(3)),
        ("cpu power", |s| s.cpu_power_limited = Some(true)),
        ("gpu power", |s| s.gpu_power_limited = Some(true)),
    ];
    // The same candidate with a readable, calm baseline is a plain improvement, so the guard is
    // the only reason for the refusal.
    let calm = compare_guard(
        |s| {
            s.thermal_degraded = Some(false);
            s.thermal_throttle_count = Some(0);
            s.cpu_power_limited = Some(false);
            s.gpu_power_limited = Some(false);
        },
        |_| {},
    );
    assert!(
        matches!(calm, ExperimentResult::Improved { .. }),
        "{calm:?}"
    );
    for (name, adverse) in &cases {
        let result = compare_guard(unreadable, adverse);
        assert!(
            matches!(result, ExperimentResult::Inconclusive { .. }),
            "{name}: {result:?}"
        );
    }
}

#[test]
fn one_more_foreground_event_per_100k_is_noise_and_a_real_rise_is_harm() {
    use super::super::common::significantly_higher;
    // +1 event in 100k samples is inside the counts' own uncertainty, in either direction.
    assert!(!significantly_higher((11, 100_000), (10, 100_000)));
    assert!(!significantly_higher((10, 100_000), (11, 100_000)));
    assert!(!significantly_higher((10, 100_000), (10, 100_000)));
    // A tenfold rate on the same windows is harm; so is a clear rise on small windows.
    assert!(significantly_higher((100, 100_000), (10, 100_000)));
    assert!(significantly_higher((50, 200), (1, 200)));
    // No samples is no evidence, never a veto.
    assert!(!significantly_higher((5, 0), (1, 100)));
    assert!(!significantly_higher((5, 100), (1, 0)));

    // Through the real guard: foreground latency readable in both windows, same 100k samples.
    let guard = |baseline_events: u64, candidate_events: u64| {
        let mut baseline = score(1_000, 12.0, 4);
        let mut candidate = baseline.clone();
        baseline.scored_samples = 100_000;
        candidate.scored_samples = 100_000;
        let signals = |score: &WindowScore, events: u64| {
            let mut signals = ObjectiveSignals::from_window_score(score);
            signals.foreground_over_5ms = Some(events);
            signals.signal_quality.foreground_latency = ObjectiveSignalQuality::Direct;
            signals
        };
        let (baseline_signals, candidate_signals) = (
            signals(&baseline, baseline_events),
            signals(&candidate, candidate_events),
        );
        super::super::common::foreground_guard_regressed(&ObjectiveComparisonInput {
            objective: ObjectiveKind::GameFramePacing,
            baseline: &baseline,
            candidate: &candidate,
            baseline_signals: &baseline_signals,
            candidate_signals: &candidate_signals,
            data_quality: ExperimentDataQuality::High,
            target_disappeared: false,
        })
    };
    assert!(!guard(10, 11));
    assert!(guard(10, 100));
}
