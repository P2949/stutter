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
