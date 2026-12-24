use super::*;

/// A scheduler-latency verdict claims the mechanism only unless both windows carry a direct frame outcome.
fn explain(
    frame_pacing_baseline: ObjectiveSignalQuality,
    frame_pacing_candidate: ObjectiveSignalQuality,
) -> String {
    let baseline = score(1_000, 12.0, 1);
    let candidate = baseline.clone();
    let mut baseline_signals = runnable::runnable(&baseline, 4_000_000);
    let mut candidate_signals = runnable::runnable(&candidate, 2_000_000);
    baseline_signals.signal_quality.frame_pacing = frame_pacing_baseline;
    candidate_signals.signal_quality.frame_pacing = frame_pacing_candidate;
    let decision = explain_for_objective(ObjectiveComparisonInput {
        objective: ObjectiveKind::GameRunnableLatency,
        baseline: &baseline,
        candidate: &candidate,
        baseline_signals: &baseline_signals,
        candidate_signals: &candidate_signals,
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    });
    let kept = matches!(
        decision.experiment_result(),
        ExperimentResult::Improved { .. }
    );
    format!("{}|{}|{kept}", decision.mechanism_only, decision.summary())
}

#[test]
fn a_latency_keep_without_a_direct_frame_outcome_in_both_windows_claims_the_mechanism_only() {
    use ObjectiveSignalQuality::{Direct, Missing};
    // A direct frame outcome in both windows: a keep, and no mechanism-only claim.
    let both = explain(Direct, Direct);
    assert!(
        both.starts_with("false|") && both.ends_with("|true"),
        "{both}"
    );
    assert!(!both.contains("claim=mechanism_only"), "{both}");
    // Neither window has one: the keep stands, but only as a claim about the mechanism.
    let neither = explain(Missing, Missing);
    assert!(
        neither.starts_with("true|") && neither.ends_with("|true"),
        "{neither}"
    );
    assert!(neither.contains("claim=mechanism_only"), "{neither}");
    // One window only: not a keep at all, and still flagged.
    for (baseline, candidate) in [(Direct, Missing), (Missing, Direct)] {
        let one_sided = explain(baseline, candidate);
        assert!(
            one_sided.starts_with("true|") && one_sided.ends_with("|false"),
            "{one_sided}"
        );
    }
}

#[test]
fn a_latency_keep_needs_the_cpus_own_thermal_evidence_in_both_windows() {
    use ObjectiveSignalQuality::{Derived, Direct, Missing};
    // Derived is what a GPU temperature alone gives: it does not observe the CPU the action runs on.
    for (baseline_thermal, candidate_thermal, kept) in [
        (Direct, Direct, true),
        (Derived, Direct, false),
        (Direct, Derived, false),
        (Derived, Derived, false),
        (Missing, Direct, false),
        (Direct, Missing, false),
    ] {
        let baseline = score(1_000, 12.0, 1);
        let candidate = baseline.clone();
        let mut baseline_signals = runnable::runnable(&baseline, 4_000_000);
        let mut candidate_signals = runnable::runnable(&candidate, 2_000_000);
        baseline_signals.signal_quality.thermal = baseline_thermal;
        candidate_signals.signal_quality.thermal = candidate_thermal;
        let decision = explain_for_objective(ObjectiveComparisonInput {
            objective: ObjectiveKind::GameRunnableLatency,
            baseline: &baseline,
            candidate: &candidate,
            baseline_signals: &baseline_signals,
            candidate_signals: &candidate_signals,
            data_quality: ExperimentDataQuality::High,
            target_disappeared: false,
        });
        assert_eq!(
            matches!(
                decision.experiment_result(),
                ExperimentResult::Improved { .. }
            ),
            kept,
            "{baseline_thermal:?} {candidate_thermal:?}: {}",
            decision.summary()
        );
    }
}
