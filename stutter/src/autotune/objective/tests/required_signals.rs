use super::*;

/// The mandatory channels are per objective: an objective whose own evidence is unreadable names exactly those channels,
/// and the others do not invent requirements they cannot meet.
#[test]
fn each_objective_names_exactly_its_own_missing_mandatory_signals() {
    let nothing = ObjectiveSignals::default();
    let table: [(ObjectiveKind, &[&str]); 9] = [
        (
            ObjectiveKind::IoLatency,
            &["block_io_overlap_count", "block_io_worst_latency_ns"],
        ),
        (
            ObjectiveKind::IrqOverlapReduction,
            &["irq_overlap_count", "irq_worst_overlap_ns"],
        ),
        (
            ObjectiveKind::ThermalRecovery,
            &["thermal_degraded", "thermal_throttle_count"],
        ),
        (ObjectiveKind::StutterScore, &[]),
        (ObjectiveKind::GameFramePacing, &[]),
        (ObjectiveKind::GameRunnableLatency, &[]),
        (ObjectiveKind::DesktopInteractivity, &[]),
        (ObjectiveKind::BrowserInteractivity, &[]),
        (
            ObjectiveKind::CompileThroughputWithForegroundProtection,
            &[],
        ),
    ];
    for (objective, expected) in table {
        assert_eq!(
            nothing.missing_required_signals_for(objective),
            expected,
            "{objective:?}"
        );
    }
    // Once its own channels are read, the objective reports nothing missing.
    let io = ObjectiveSignals {
        block_io_overlap_count: Some(0),
        block_io_worst_latency_ns: Some(0),
        ..ObjectiveSignals::default()
    };
    assert!(
        io.missing_required_signals_for(ObjectiveKind::IoLatency)
            .is_empty()
    );
    assert_eq!(
        io.missing_required_signals_for(ObjectiveKind::IrqOverlapReduction),
        ["irq_overlap_count", "irq_worst_overlap_ns"]
    );
}

/// Two windows of identical source quality keep it; two of different quality are only as good as the worse one.
#[test]
fn a_pair_is_as_good_as_its_worse_window_and_identical_quality_is_kept() {
    use ObjectiveSignalQuality::{Approximate, Derived, Direct, Missing};

    use super::super::decision::pair_quality;
    let order = [Direct, Derived, Approximate, Missing];
    for (i, a) in order.into_iter().enumerate() {
        assert_eq!(pair_quality(a, a), a, "identical quality {a:?} is kept");
        for (j, b) in order.into_iter().enumerate() {
            let worse = order[i.max(j)];
            assert_eq!(pair_quality(a, b), worse, "{a:?} with {b:?}");
            assert_eq!(pair_quality(b, a), worse, "{b:?} with {a:?}");
        }
    }
}
