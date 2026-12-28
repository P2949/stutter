use super::{decision::ObjectiveOutcome, *};
mod compile_fixed_work;
mod contract_matrix;
mod guard_without_baseline;
mod mechanism_only;
mod required_signals;
mod runnable;
use crate::{
    autotune::{
        comparison::{ExperimentDataQuality, ExperimentResult},
        experiment::WindowScore,
    },
    scorer::StutterScore,
};

fn score(total: u64, frame_p99_ms: f64, over_5ms: u64) -> WindowScore {
    WindowScore {
        started_unix_nanos: 1,
        finished_unix_nanos: 2,
        interval_count: 5,
        scored_samples: 100,
        scored_task_count: 1,
        score: StutterScore {
            total,
            frame_p99_ms,
            over_5ms,
            ..StutterScore::default()
        },
    }
}

fn compare(
    objective: ObjectiveKind,
    baseline: &WindowScore,
    candidate: &WindowScore,
    baseline_signals: &ObjectiveSignals,
    candidate_signals: &ObjectiveSignals,
) -> ExperimentResult {
    compare_for_objective(ObjectiveComparisonInput {
        objective,
        baseline,
        candidate,
        baseline_signals,
        candidate_signals,
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    })
}

fn io_signals(score: &WindowScore, count: u64, worst_latency_ns: u64) -> ObjectiveSignals {
    ObjectiveSignals {
        block_io_overlap_count: Some(count),
        block_io_worst_latency_ns: Some(worst_latency_ns),
        ..ObjectiveSignals::from_window_score(score)
    }
}

fn irq_signals(score: &WindowScore, count: u64, worst_overlap_ns: u64) -> ObjectiveSignals {
    ObjectiveSignals {
        irq_overlap_count: Some(count),
        irq_worst_overlap_ns: Some(worst_overlap_ns),
        ..ObjectiveSignals::from_window_score(score)
    }
}

fn thermal_signals(score: &WindowScore, degraded: bool, throttle_count: u64) -> ObjectiveSignals {
    ObjectiveSignals {
        thermal_degraded: Some(degraded),
        thermal_throttle_count: Some(throttle_count),
        ..ObjectiveSignals::from_window_score(score)
    }
}

fn compile_signals(
    score: &WindowScore,
    progress_intervals: u64,
    progress_samples: u64,
) -> ObjectiveSignals {
    ObjectiveSignals {
        compile_activity_intervals: Some(progress_intervals),
        compile_activity_samples: Some(progress_samples),
        compile_activity_source: Some("test-progress".to_owned()),
        signal_quality: ObjectiveSignalQualitySnapshot {
            compile_throughput: ObjectiveSignalQuality::Direct,
            ..ObjectiveSignals::from_window_score(score).signal_quality
        },
        ..ObjectiveSignals::from_window_score(score)
    }
}

#[test]
fn longer_compile_activity_cannot_claim_improved_throughput() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = compile_signals(&baseline, 20, 2_000);
    let candidate_signals = compile_signals(&candidate, 30, 3_000);
    let result = compare(
        ObjectiveKind::CompileThroughputWithForegroundProtection,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );
    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn compile_activity_never_provides_a_primary_throughput_verdict() {
    for candidate_total in [800, 1_000, 1_200] {
        for candidate_activity in [0, 10, 20, 30] {
            let baseline = score(1_000, 12.0, 1);
            let candidate = score(candidate_total, 12.0, 1);
            let result = compare(
                ObjectiveKind::CompileThroughputWithForegroundProtection,
                &baseline,
                &candidate,
                &compile_signals(&baseline, 20, 2_000),
                &compile_signals(&candidate, candidate_activity, candidate_activity * 100),
            );
            assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
        }
    }
}

#[test]
fn historical_compile_progress_deserializes_as_activity_without_direct_throughput() {
    let mut value = serde_json::to_value(ObjectiveSignals::default()).unwrap();
    value["compile_progress_intervals"] = serde_json::json!(30);
    value["compile_progress_samples"] = serde_json::json!(3_000);
    value["compile_progress_source"] = serde_json::json!("legacy");
    value["signal_quality"]["compile_throughput"] = serde_json::json!("direct");
    let signals: ObjectiveSignals = serde_json::from_value(value).unwrap();
    assert_eq!(signals.compile_activity_intervals, Some(30));
    assert_eq!(signals.compile_activity_samples, Some(3_000));
    assert_eq!(signals.compile_activity_source.as_deref(), Some("legacy"));
    assert_eq!(signals.compile_throughput_signal().direct_progress(), None);
    assert_eq!(
        signals.compile_throughput_signal().quality,
        ObjectiveSignalQuality::Missing
    );
    let serialized = serde_json::to_value(signals).unwrap();
    assert!(serialized.get("compile_progress_intervals").is_none());
    assert_eq!(serialized["compile_activity_intervals"], 30);
}

#[test]
fn game_objective_rejects_frame_p99_regression_even_when_total_improves() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 20.0, 1);

    let mut baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let mut candidate_signals = ObjectiveSignals::from_window_score(&candidate);
    for signals in [&mut baseline_signals, &mut candidate_signals] {
        signals.signal_quality.frame_pacing = ObjectiveSignalQuality::Direct;
        signals.frame_samples = Some(2_400);
    }
    let result = compare(
        ObjectiveKind::GameFramePacing,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn desktop_objective_rejects_over_5ms_regression() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 2);

    let baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let candidate_signals = ObjectiveSignals::from_window_score(&candidate);
    let result = compare(
        ObjectiveKind::DesktopInteractivity,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn default_score_objective_keeps_existing_improvement_path() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);

    let baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let candidate_signals = ObjectiveSignals::from_window_score(&candidate);
    let result = compare(
        ObjectiveKind::StutterScore,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Improved { .. }));
}

#[test]
fn compile_activity_cannot_override_proxy_regression() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_200, 12.0, 1);
    let baseline_signals = compile_signals(&baseline, 4, 400);
    let candidate_signals = compile_signals(&candidate, 8, 800);

    let result = compare(
        ObjectiveKind::CompileThroughputWithForegroundProtection,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn compile_objective_missing_direct_signal_is_inconclusive() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let candidate_signals = ObjectiveSignals::from_window_score(&candidate);

    let result = compare(
        ObjectiveKind::CompileThroughputWithForegroundProtection,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn compile_throughput_signal_missing_direct_has_no_fallback() {
    let baseline = score(1_000, 12.0, 1);
    let signals = ObjectiveSignals::from_window_score(&baseline);

    let signal = signals.compile_throughput_signal();

    assert_eq!(signal.quality, ObjectiveSignalQuality::Missing);
    assert_eq!(signal.direct_progress(), None);
    assert!(
        signal
            .degraded_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("direct compile throughput unavailable"))
    );
}

#[test]
fn objective_decision_explains_missing_compile_throughput() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_200, 12.0, 1);
    let baseline_signals = compile_signals(&baseline, 4, 400);
    let candidate_signals = compile_signals(&candidate, 8, 800);

    let decision = explain_for_objective(ObjectiveComparisonInput {
        objective: ObjectiveKind::CompileThroughputWithForegroundProtection,
        baseline: &baseline,
        candidate: &candidate,
        baseline_signals: &baseline_signals,
        candidate_signals: &candidate_signals,
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    });

    assert!(matches!(
        decision.outcome,
        ObjectiveOutcome::Inconclusive { .. }
    ));
    assert_eq!(
        decision.primary_signal.name,
        "compile_fixed_work_elapsed_ns"
    );
    assert_eq!(
        decision.primary_signal.quality,
        ObjectiveSignalQuality::Missing
    );
    assert!(decision.guard_failures.is_empty());
    assert_eq!(decision.confidence, crate::diagnosis::Confidence::Low);
}

#[test]
fn objective_decision_records_guard_failures() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 15.0, 1);
    let baseline_signals = compile_signals(&baseline, 4, 400);
    let candidate_signals = compile_signals(&candidate, 8, 800);

    let decision = explain_for_objective(ObjectiveComparisonInput {
        objective: ObjectiveKind::CompileThroughputWithForegroundProtection,
        baseline: &baseline,
        candidate: &candidate,
        baseline_signals: &baseline_signals,
        candidate_signals: &candidate_signals,
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    });

    assert!(matches!(
        decision.outcome,
        ObjectiveOutcome::Regressed { .. }
    ));
    assert!(
        decision
            .guard_failures
            .iter()
            .any(|failure| failure.guard == "foreground_frame_pacing")
    );
    assert!(decision.summary().contains("guard_failures="));
}

#[test]
fn io_objective_is_inconclusive_when_io_signal_does_not_improve() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = io_signals(&baseline, 1, 2_000_000);
    let candidate_signals = io_signals(&candidate, 1, 2_000_000);

    let result = compare(
        ObjectiveKind::IoLatency,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn io_objective_improves_when_io_overlap_drops_even_if_generic_score_is_flat() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    let baseline_signals = io_signals(&baseline, 3, 2_000_000);
    let candidate_signals = io_signals(&candidate, 1, 2_000_000);

    let result = compare(
        ObjectiveKind::IoLatency,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Improved { .. }));
}

#[test]
fn io_objective_rejects_when_io_overlap_worsens_even_if_generic_score_improves() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = io_signals(&baseline, 1, 2_000_000);
    let candidate_signals = io_signals(&candidate, 2, 3_000_000);

    let result = compare(
        ObjectiveKind::IoLatency,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn io_objective_rejects_when_required_signals_missing() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let candidate_signals = ObjectiveSignals::from_window_score(&candidate);

    let result = compare(
        ObjectiveKind::IoLatency,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn irq_objective_improves_when_overlap_drops_even_if_generic_score_is_flat() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    let baseline_signals = irq_signals(&baseline, 3, 5_000_000);
    let candidate_signals = irq_signals(&candidate, 1, 5_000_000);

    let result = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Improved { .. }));

    // The same drop seen only by approximate attribution earns nothing.
    let mut approximate = candidate_signals.clone();
    approximate.signal_quality.irq_overlap = ObjectiveSignalQuality::Approximate;
    let result = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &baseline_signals,
        &approximate,
    );
    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn irq_objective_rejects_when_overlap_worsens_even_if_generic_score_improves() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = irq_signals(&baseline, 1, 5_000_000);
    let candidate_signals = irq_signals(&candidate, 2, 6_000_000);

    let result = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn irq_objective_rejects_when_required_signals_missing() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let candidate_signals = ObjectiveSignals::from_window_score(&candidate);

    let result = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Inconclusive { .. }));
}

#[test]
fn thermal_objective_improves_when_candidate_clears_degraded_state() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    let baseline_signals = thermal_signals(&baseline, true, 1);
    let candidate_signals = thermal_signals(&candidate, false, 1);

    let result = compare(
        ObjectiveKind::ThermalRecovery,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Improved { .. }));
}

#[test]
fn thermal_objective_improves_when_throttle_count_drops() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    let baseline_signals = thermal_signals(&baseline, false, 3);
    let candidate_signals = thermal_signals(&candidate, false, 1);

    let result = compare(
        ObjectiveKind::ThermalRecovery,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Improved { .. }));
}

#[test]
fn thermal_objective_rejects_new_thermal_degradation() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = thermal_signals(&baseline, false, 0);
    let candidate_signals = thermal_signals(&candidate, true, 1);

    let result = compare(
        ObjectiveKind::ThermalRecovery,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn thermal_objective_rejects_new_power_limit() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let baseline_signals = ObjectiveSignals {
        cpu_power_limited: Some(false),
        ..thermal_signals(&baseline, false, 0)
    };
    let candidate_signals = ObjectiveSignals {
        cpu_power_limited: Some(true),
        ..thermal_signals(&candidate, false, 0)
    };

    let result = compare(
        ObjectiveKind::ThermalRecovery,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn power_or_thermal_regression_rejects_frame_pacing_improvement() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 11.0, 1);
    let baseline_signals = ObjectiveSignals {
        gpu_power_limited: Some(false),
        ..thermal_signals(&baseline, false, 0)
    };
    let candidate_signals = ObjectiveSignals {
        gpu_power_limited: Some(true),
        ..thermal_signals(&candidate, true, 1)
    };

    let result = compare(
        ObjectiveKind::GameFramePacing,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );

    assert!(matches!(result, ExperimentResult::Regressed { .. }));
}

#[test]
fn decision_contract_is_source_bound_and_historical_decisions_remain_readable() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let signals = ObjectiveSignals::from_window_score(&baseline);
    let decision = explain_for_objective(ObjectiveComparisonInput {
        objective: ObjectiveKind::StutterScore,
        baseline: &baseline,
        candidate: &candidate,
        baseline_signals: &signals,
        candidate_signals: &signals,
        data_quality: ExperimentDataQuality::High,
        target_disappeared: false,
    });
    assert_eq!(
        decision.objective_contract,
        Some(ObjectiveKind::StutterScore.descriptor())
    );
    assert!(
        decision
            .summary()
            .contains("primary_metric=normalized_score_per_sample")
    );
    let mut old = serde_json::to_value(&decision).unwrap();
    old.as_object_mut().unwrap().remove("objective_contract");
    let restored: decision::ObjectiveDecision = serde_json::from_value(old).unwrap();
    assert_eq!(restored.objective_contract, None);
    assert_eq!(restored.experiment_result(), decision.experiment_result());
}

#[test]
fn frame_pacing_is_direct_only_and_never_keeps_on_derived_or_unchanged_evidence() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(700, 4.0, 1);
    let mut baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let mut candidate_signals = ObjectiveSignals::from_window_score(&candidate);

    // A clearly better frame p99 from a derived source is not a keep, and the score does not rescue it.
    let derived = compare(
        ObjectiveKind::GameFramePacing,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );
    assert!(
        matches!(&derived, ExperimentResult::Inconclusive { reason } if reason.contains("direct frame source")),
        "{derived:?}"
    );

    // A direct source keeps a real improvement.
    baseline_signals.signal_quality.frame_pacing = ObjectiveSignalQuality::Direct;
    candidate_signals.signal_quality.frame_pacing = ObjectiveSignalQuality::Direct;
    baseline_signals.frame_samples = Some(2_400);
    candidate_signals.frame_samples = Some(2_400);
    let direct = compare(
        ObjectiveKind::GameFramePacing,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );
    assert!(
        matches!(direct, ExperimentResult::Improved { .. }),
        "{direct:?}"
    );

    // Unchanged direct frame evidence stays inconclusive even though the normalized score improved.
    candidate_signals.frame_p99_ms = baseline_signals.frame_p99_ms;
    let unchanged = compare(
        ObjectiveKind::GameFramePacing,
        &baseline,
        &candidate,
        &baseline_signals,
        &candidate_signals,
    );
    assert!(
        matches!(unchanged, ExperimentResult::Inconclusive { .. }),
        "{unchanged:?}"
    );
}

#[test]
fn frame_pacing_needs_a_sufficient_population_and_a_change_that_clears_the_threshold() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(700, 4.0, 1);
    let mut baseline_signals = ObjectiveSignals::from_window_score(&baseline);
    let mut candidate_signals = ObjectiveSignals::from_window_score(&candidate);
    for signals in [&mut baseline_signals, &mut candidate_signals] {
        signals.signal_quality.frame_pacing = ObjectiveSignalQuality::Direct;
        signals.frame_samples = Some(2_400);
    }
    let run = |b: &ObjectiveSignals, c: &ObjectiveSignals| {
        compare(ObjectiveKind::GameFramePacing, &baseline, &candidate, b, c)
    };
    assert!(matches!(
        run(&baseline_signals, &candidate_signals),
        ExperimentResult::Improved { .. }
    ));
    // Too few frames in either window is never a keep.
    candidate_signals.frame_samples = Some(10);
    assert!(matches!(
        run(&baseline_signals, &candidate_signals),
        ExperimentResult::Inconclusive { reason } if reason.contains("valid frames")
    ));
    candidate_signals.frame_samples = Some(2_400);
    // A change inside the threshold is inconclusive in both directions.
    candidate_signals.frame_p99_ms = Some(11.0);
    assert!(matches!(
        run(&baseline_signals, &candidate_signals),
        ExperimentResult::Inconclusive { .. }
    ));
    candidate_signals.frame_p99_ms = Some(13.0);
    assert!(matches!(
        run(&baseline_signals, &candidate_signals),
        ExperimentResult::Inconclusive { .. }
    ));
    candidate_signals.frame_p99_ms = Some(20.0);
    assert!(matches!(
        run(&baseline_signals, &candidate_signals),
        ExperimentResult::Regressed { .. }
    ));
}

#[test]
fn one_counted_event_that_did_not_recur_is_not_an_improvement() {
    use super::common::improved_count_with_generic_guard;
    let generic = || ExperimentResult::Inconclusive {
        reason: "score unchanged".to_owned(),
    };
    for (baseline, candidate) in [(1, 0), (2, 1)] {
        assert!(matches!(
            improved_count_with_generic_guard(generic(), baseline, candidate),
            ExperimentResult::Inconclusive { .. }
        ));
    }
    assert!(matches!(
        improved_count_with_generic_guard(generic(), 3, 1),
        ExperimentResult::Improved { .. }
    ));
}
