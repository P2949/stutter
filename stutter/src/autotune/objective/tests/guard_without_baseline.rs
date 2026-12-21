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
