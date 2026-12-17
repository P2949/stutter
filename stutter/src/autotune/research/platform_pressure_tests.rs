use super::*;
use crate::autotune::research::{
    gpu_health::{GpuResetProbe, ResetScan},
    machine_check::{BASELINE_SCHEMA, MachineChecks, classify},
};

const LINE: &str =
    "kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150";

struct Probe(Option<MachineChecks>);

impl GpuResetProbe for Probe {
    fn resets_since(&mut self, _: u64) -> anyhow::Result<ResetScan> {
        anyhow::bail!("not used")
    }
    fn machine_checks(&mut self) -> Option<MachineChecks> {
        self.0.take()
    }
}

fn guard(checks: Option<MachineChecks>, dir: &Path) -> GpuGuard {
    GpuGuard::new(Box::new(Probe(checks)), dir.to_path_buf())
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("platform-pressure-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    dir
}

fn write_baseline(dir: &Path, corrected: u32) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(BASELINE_FILE);
    std::fs::write(
        &path,
        format!(
            r#"{{"schema_version":{BASELINE_SCHEMA},"reviewed_unix":1,"banks":[{{"processor":3,"bank":0,"corrected":{corrected},"severe":0}}]}}"#
        ),
    )
    .unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn an_unreadable_platform_and_a_recurring_history_withhold_cpu_pressure() {
    let dir = temp("withhold");
    assert!(
        guard(None, &dir).cpu_pressure_withheld(),
        "unknown is not cleared"
    );
    let history = classify(&[LINE; 3].join("\n"), 1_800_000_000);
    assert!(guard(Some(history), &dir).cpu_pressure_withheld());
    let quiet = classify("", 1_800_000_000);
    assert!(!guard(Some(quiet), &dir).cpu_pressure_withheld());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn only_a_reviewed_baseline_covering_every_bank_lifts_it_and_new_events_withhold_again() {
    let dir = temp("baseline");
    write_baseline(&dir, 3);
    let reviewed = classify(&[LINE; 3].join("\n"), 1_800_000_000);
    assert!(!guard(Some(reviewed), &dir).cpu_pressure_withheld());
    let grown = classify(&[LINE; 4].join("\n"), 1_800_000_000);
    assert!(
        guard(Some(grown), &dir).cpu_pressure_withheld(),
        "a new event beyond the review"
    );
    let other_bank = "mce: [Hardware Error]: CPU 5: Machine Check: 0 Bank 2: 9400004000040150";
    let text = format!("{}\n{other_bank}", [LINE; 3].join("\n"));
    assert!(guard(Some(classify(&text, 1_800_000_000)), &dir).cpu_pressure_withheld());
    // A baseline that is not owned and private is not read, so it clears nothing.
    std::fs::set_permissions(
        dir.join(BASELINE_FILE),
        std::os::unix::fs::PermissionsExt::from_mode(0o666),
    )
    .unwrap();
    let again = classify(&[LINE; 3].join("\n"), 1_800_000_000);
    assert!(guard(Some(again), &dir).cpu_pressure_withheld());
    std::fs::remove_dir_all(&dir).unwrap();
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
