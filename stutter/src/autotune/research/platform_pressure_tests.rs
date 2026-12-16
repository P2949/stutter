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

#[test]
fn a_tool_without_guard_state_is_withheld_by_a_recurring_history_and_never_by_a_quiet_journal() {
    assert!(!cpu_pressure_withheld_by_journal("", 1_800_000_000));
    assert!(cpu_pressure_withheld_by_journal(
        &[LINE; 3].join("\n"),
        1_800_000_000
    ));
}
