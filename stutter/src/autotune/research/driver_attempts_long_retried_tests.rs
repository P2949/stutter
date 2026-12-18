use crate::autotune::research::{
    child_verify::AttemptProcess,
    driver_attempts::resident::latency_document,
    resident_observer::{AttemptResident, owner::VALUE_PREFIX},
    treatment::Treatment,
};

/// An interrupted earlier try of a slot (another process, under another owner policy) is not that slot's window.
pub(super) fn check(
    schedule: &[Treatment],
    processes: &[AttemptProcess],
    receipts: &[serde_json::Value],
    windows: &dyn Fn(u64, u64) -> Vec<AttemptResident>,
) {
    let mut windows = windows(20_000_000, 1_500_000);
    let alone = latency_document(schedule, processes, receipts, &windows);
    let mut earlier = windows[0].clone();
    earlier.target.start_ticks += 1;
    let other_policy = format!("{VALUE_PREFIX}tool=other");
    earlier.host_samples.insert(other_policy, 1);
    windows.insert(0, earlier);
    assert!(alone.is_some());
    assert_eq!(
        latency_document(schedule, processes, receipts, &windows),
        alone
    );
}

/// A retry that would write the same unsealed note is accepted; a different record under that name is refused and
/// kept as it is.
pub(super) fn different_unsealed_note_is_refused(
    runner: &crate::autotune::research::driver_attempts::DriverStudyAttempts,
    study: &std::path::Path,
) {
    let note = study.join(crate::autotune::research::driver_attempts::UNSEALED_FILE);
    let again = || runner.archive_unsealed(&std::fs::File::open(study).unwrap(), &[]);
    again().unwrap();
    let held = std::fs::read(&note).unwrap();
    let other: &[u8] = br#"{"processes":[]}"#;
    std::fs::write(&note, other).unwrap();
    assert!(again().is_err());
    assert_eq!(std::fs::read(&note).unwrap(), other);
    std::fs::write(&note, held).unwrap();
}
