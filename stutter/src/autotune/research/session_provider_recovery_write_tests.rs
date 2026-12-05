use super::*;

#[test]
fn a_failed_recovery_record_write_keeps_the_last_durable_record() {
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("s.cleanup.json");
    let recovery = RecoveryRecord::open(&record, crate::syscall::geteuid()).unwrap();
    recovery.write(b"durable-old").unwrap();

    // Fail the real replacement before it can create its temporary file. The previous canonical
    // record must remain available for the next process to reconcile.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    assert!(recovery.write(b"new-state").is_err());
    assert_eq!(std::fs::read(&record).unwrap(), b"durable-old");
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();

    drop(recovery);
    let restarted = RecoveryRecord::open(&record, crate::syscall::geteuid()).unwrap();
    assert_eq!(std::fs::read(&record).unwrap(), b"durable-old");
    restarted.write(b"settled").unwrap();
    assert_eq!(std::fs::read(record).unwrap(), b"settled");
}
