use super::*;

/// A45-05: the report says how far back the journal can actually be read, so a quiet search is read against that span;
/// a journal that cannot be read says nothing rather than a span.
#[test]
fn the_journal_coverage_names_the_boots_and_the_oldest_kernel_entry_it_can_read() {
    let (_dir, path) = journal(
        "echo '1699999000.000001 host kernel: old'; echo '1700000500.000002 host kernel: new'; exit 0",
    );
    let mut probe = JournalGpuResetProbe::new(path).unwrap();
    let mut coverage = probe.journal_coverage();
    for _ in 0..50 {
        if coverage.is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        coverage = probe.journal_coverage();
    }
    let coverage = coverage.expect("the journal is readable");
    assert_eq!(
        (coverage.boots, coverage.earliest_unix, coverage.truncated),
        (1, 1_699_999_000, false)
    );
    let (_dir, path) = journal("echo 'Journal file is corrupted' >&2; exit 0");
    assert!(
        JournalGpuResetProbe::new(path)
            .unwrap()
            .journal_coverage()
            .is_none()
    );
}
