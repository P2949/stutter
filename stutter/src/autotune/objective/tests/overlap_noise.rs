use super::*;

#[test]
fn an_overlap_rise_inside_the_measured_noise_is_not_a_regression_and_earns_nothing() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(800, 12.0, 1);
    let verdict = |before: (u64, u64), after: (u64, u64)| {
        compare(
            ObjectiveKind::IoLatency,
            &baseline,
            &candidate,
            &io_signals(&baseline, before.0, before.1),
            &io_signals(&candidate, after.0, after.1),
        )
    };
    let inconclusive =
        |result: ExperimentResult| matches!(result, ExperimentResult::Inconclusive { .. });
    let regressed = |result: ExperimentResult| matches!(result, ExperimentResult::Regressed { .. });

    // Counts: 100 to 112 is noise, 100 to 112.5 percent is not, and anything from none is a rise.
    assert!(inconclusive(verdict(
        (1_000, 5_000_000),
        (1_010, 5_000_000)
    )));
    assert!(regressed(verdict((1_000, 5_000_000), (1_125, 5_000_000))));
    assert!(regressed(verdict((0, 500_000), (1, 1_500_000))));
    // The worst case: up to a quarter is noise, and so is any movement below the significance floor.
    assert!(inconclusive(verdict((10, 8_000_000), (10, 9_900_000))));
    assert!(regressed(verdict((10, 8_000_000), (10, 10_000_000))));
    assert!(inconclusive(verdict((0, 200_000), (0, 900_000))));
    // Its improvement needs the same quarter.
    assert!(inconclusive(verdict((10, 10_000_000), (10, 8_000_000))));
    assert!(matches!(
        verdict((10, 10_000_000), (10, 7_500_000)),
        ExperimentResult::Improved { .. }
    ));
    // Fewer events never buy a worse worst case, however small the rise.
    assert!(inconclusive(verdict((100, 8_000_000), (50, 8_000_001))));
}

#[test]
fn irq_objective_improves_when_overlap_drops_even_if_generic_score_is_flat() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    // 3 events falling to 1 is within their noise.
    let few = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &irq_signals(&baseline, 3, 5_000_000),
        &irq_signals(&candidate, 1, 5_000_000),
    );
    assert!(matches!(few, ExperimentResult::Inconclusive { .. }));
    // So is the worst case of a single event.
    let single = compare(
        ObjectiveKind::IrqOverlapReduction,
        &baseline,
        &candidate,
        &irq_signals(&baseline, 1, 8_000_000),
        &irq_signals(&candidate, 1, 5_000_000),
    );
    assert!(matches!(single, ExperimentResult::Inconclusive { .. }));
    let baseline_signals = irq_signals(&baseline, 20, 5_000_000);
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
fn a_thermal_throttle_count_that_fell_within_its_noise_earns_nothing() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_000, 12.0, 1);
    let judged = |before, after| {
        compare(
            ObjectiveKind::ThermalRecovery,
            &baseline,
            &candidate,
            &thermal_signals(&baseline, false, before),
            &thermal_signals(&candidate, false, after),
        )
    };
    assert!(matches!(
        judged(3, 2),
        ExperimentResult::Inconclusive { .. }
    ));
    assert!(matches!(judged(40, 10), ExperimentResult::Improved { .. }));
}

/// Noise in a count never softens a score that says the candidate did harm.
#[test]
fn a_count_within_its_noise_does_not_swallow_a_regressed_score() {
    let baseline = score(1_000, 12.0, 1);
    let candidate = score(1_300, 12.0, 1);
    for (kind, before, after) in [
        (
            ObjectiveKind::ThermalRecovery,
            thermal_signals(&baseline, false, 3),
            thermal_signals(&candidate, false, 2),
        ),
        (
            ObjectiveKind::IrqOverlapReduction,
            irq_signals(&baseline, 3, 2_000_000),
            irq_signals(&candidate, 2, 2_000_000),
        ),
    ] {
        let result = compare(kind, &baseline, &candidate, &before, &after);
        assert!(
            matches!(result, ExperimentResult::Regressed { .. }),
            "{kind:?}: {result:?}"
        );
    }
}
