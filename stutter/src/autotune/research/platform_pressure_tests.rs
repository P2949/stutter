use super::*;
use crate::autotune::research::{
    gpu_health::{GpuResetProbe, ResetScan},
    machine_check::{BASELINE_SCHEMA, MachineChecks, PlatformIdentity, classify},
};

const NOW: u64 = 1_800_000_000;
const CORRECTED: &str = "9400004000040150";

/// One record at second `at`.
fn line(at: u64, status: &str) -> String {
    format!("{at}.000001 h kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: {status}")
}

fn history(seconds: &[u64]) -> MachineChecks {
    let text: Vec<_> = seconds.iter().map(|at| line(*at, CORRECTED)).collect();
    classify(&text.join("\n"), NOW)
}

struct Probe(Option<MachineChecks>, &'static str);

impl GpuResetProbe for Probe {
    fn resets_since(&mut self, _: u64) -> anyhow::Result<ResetScan> {
        anyhow::bail!("not used")
    }
    fn machine_checks(&mut self) -> Option<MachineChecks> {
        self.0.take().map(|mut checks| {
            checks.platform = Some(PlatformIdentity {
                bios_version: self.1.to_string(),
                microcode: "0x1".to_string(),
            });
            checks
        })
    }
}

fn withheld(checks: Option<MachineChecks>, bios: &'static str, dir: &Path) -> bool {
    GpuGuard::new(Box::new(Probe(checks, bios)), dir.to_path_buf()).cpu_pressure_withheld()
}

/// The owner's review of the corrected records at `seconds`, made at `reviewed`.
fn write_baseline(dir: &Path, seconds: &[u64], reviewed: u64) {
    use std::os::unix::fs::PermissionsExt;
    let events: Vec<_> = seconds
        .iter()
        .map(|at| {
            format!(r#"{{"time":"{at}.000001","processor":3,"bank":0,"status":"{CORRECTED}"}}"#)
        })
        .collect();
    let path = dir.join(BASELINE_FILE);
    std::fs::write(
        &path,
        format!(
            r#"{{"schema_version":{BASELINE_SCHEMA},"reviewed_unix":{reviewed},"bios_version":"B1","microcode":"0x1","events":[{}]}}"#,
            events.join(",")
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn an_unreadable_platform_and_a_recurring_history_withhold_cpu_pressure() {
    let dir = tempfile::tempdir().unwrap();
    assert!(withheld(None, "B1", dir.path()), "unknown is not cleared");
    assert!(withheld(Some(history(&[1, 2, 3])), "B1", dir.path()));
    assert!(!withheld(Some(history(&[])), "B1", dir.path()));
}

#[test]
fn a_review_lifts_only_the_records_it_lists_under_the_same_firmware() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    write_baseline(dir, &[1, 2, 3], 10);
    assert!(!withheld(Some(history(&[1, 2, 3])), "B1", dir));
    // Old records pruned away stay cleared.
    assert!(!withheld(Some(history(&[3])), "B1", dir));
    // Old ones pruned and a new one on the same bank: fewer than reviewed, still withheld.
    assert!(withheld(Some(history(&[3, 11])), "B1", dir));
    assert!(
        withheld(Some(history(&[11])), "B1", dir),
        "one fresh corrected record"
    );
    assert!(
        withheld(Some(history(&[3, 3])), "B1", dir),
        "more copies than reviewed"
    );
    let severe = classify(&line(2, "b400004000040150"), NOW);
    assert!(
        withheld(Some(severe), "B1", dir),
        "another status at a reviewed time"
    );
    assert!(
        withheld(Some(history(&[1, 2, 3])), "B2", dir),
        "another firmware"
    );
    // A review dated in the future, or listing a record from after its own date, is not one.
    write_baseline(dir, &[1], NOW * 2);
    assert!(withheld(Some(history(&[1])), "B1", dir));
    write_baseline(dir, &[20], 10);
    assert!(withheld(Some(history(&[20])), "B1", dir));
    // A review that is there but not private is not read, and is not taken for none.
    write_baseline(dir, &[1], 10);
    std::fs::set_permissions(
        dir.join(BASELINE_FILE),
        std::os::unix::fs::PermissionsExt::from_mode(0o666),
    )
    .unwrap();
    assert!(withheld(Some(history(&[])), "B1", dir));
}

/// A journal of `-n 1`, boot-list, coverage and search answers, each as shell text.
fn answer(kernel: &str, earlier: &str, search: &str) -> Option<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journalctl");
    let body = format!(
        "#!/bin/sh\ncase \"$*\" in\n*--list-boots*) echo '0 0123456789abcdef Mon';;\n*--until*) {earlier};;\n*'-n 1'*) {kernel};;\n*) {search};;\nesac\n"
    );
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut probe = JournalGpuResetProbe::new(path).unwrap();
    // Another test's fork may briefly hold the fresh script open for writing (ETXTBSY).
    for _ in 0..50 {
        if probe.covers(0).is_ok() && probe.machine_checks().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    refusal(&mut probe, 1_800_000_000)
}

#[test]
fn a_tool_without_guard_state_needs_a_readable_covering_and_quiet_journal() {
    const BOOT: &str = "echo '1799999999.000001 host kernel: boot'";
    const OLD: &str = "echo '1700000000.000001 host kernel: boot'";
    const QUIET: &str = "exit 1";
    let event = "1799999000.000001 h kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150";
    let thrice = format!("echo '{event}'; echo '{event}'; echo '{event}'");
    assert_eq!(answer(BOOT, OLD, QUIET), None);
    for (kernel, earlier, search) in [
        // An exit 1 that reports a problem, an empty or unreadable journal, and an unknown record.
        (
            BOOT,
            OLD,
            "echo 'Failed to open journal: Permission denied' >&2; exit 1",
        ),
        ("exit 0", OLD, QUIET),
        (
            "echo 'No journal files were opened due to insufficient permissions' >&2",
            OLD,
            QUIET,
        ),
        (
            BOOT,
            OLD,
            "echo '1799999000.000001 h kernel: mce: [Hardware Error]: CPU 3: ?'",
        ),
        (
            BOOT,
            OLD,
            "yes '1799999000.000001 h kernel: x' | head -c 100000",
        ),
        (BOOT, OLD, "exec sleep 30"),
        // The journal starts inside the recurrence window: what it forgot is unknown.
        (BOOT, BOOT, QUIET),
        (BOOT, OLD, thrice.as_str()),
    ] {
        assert!(
            answer(kernel, earlier, search).is_some(),
            "{kernel} / {earlier} / {search}"
        );
    }
}
