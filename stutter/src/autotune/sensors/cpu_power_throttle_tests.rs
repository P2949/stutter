use std::{fs, path::Path};

use super::{CpuPowerSensor, Sensor};

fn put(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

fn policy(system: &Path, number: u32) {
    let dir = system.join(format!("cpu/cpufreq/policy{number}"));
    put(&dir.join("scaling_cur_freq"), "1000000");
    put(&dir.join("scaling_max_freq"), "2000000");
    put(&dir.join("scaling_min_freq"), "800000");
}

fn base(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("stutter-throttle-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    (root.clone(), root.join("system"), root.join("class"))
}

fn throttle_cpu(
    system: &std::path::Path,
    cpu: u32,
    package: u32,
    core: u32,
    core_count: u64,
    pkg_count: u64,
) {
    let dir = system.join(format!("cpu/cpu{cpu}"));
    put(
        &dir.join("topology/physical_package_id"),
        &package.to_string(),
    );
    put(&dir.join("topology/core_id"), &core.to_string());
    put(
        &dir.join("thermal_throttle/core_throttle_count"),
        &core_count.to_string(),
    );
    put(
        &dir.join("thermal_throttle/package_throttle_count"),
        &pkg_count.to_string(),
    );
}

#[test]
fn shared_package_counters_are_counted_once_and_a_changed_set_is_not_a_delta() {
    let (root, system, class) = base("shared");
    policy(&system, 0);
    throttle_cpu(&system, 0, 0, 0, 1, 10);
    throttle_cpu(&system, 1, 0, 1, 2, 10);
    let mut sensor = CpuPowerSensor::new(&system, &class);
    sensor.start().unwrap();
    sensor.sample(1);
    throttle_cpu(&system, 0, 0, 0, 1, 13);
    throttle_cpu(&system, 1, 0, 1, 2, 13);
    let shared = sensor.sample(2);
    assert_eq!(
        shared.values["throttle_events_delta"], 3.0,
        "one package counter, not two"
    );
    // A CPU appearing changes the set: loss and a new baseline, not a spike.
    throttle_cpu(&system, 2, 0, 2, 100, 13);
    let grown = sensor.sample(3);
    assert_eq!(grown.lost, 1);
    assert!(!grown.values.contains_key("throttle_events_delta"));
    let steady = sensor.sample(4);
    assert_eq!(steady.values["throttle_events_delta"], 0.0);
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn an_unreadable_counter_rebaselines_instead_of_bridging_the_gap() {
    let (root, system, class) = base("gap");
    policy(&system, 0);
    throttle_cpu(&system, 0, 0, 0, 5, 5);
    let mut sensor = CpuPowerSensor::new(&system, &class);
    sensor.start().unwrap();
    sensor.sample(1);
    put(
        &system.join("cpu/cpu0/thermal_throttle/core_throttle_count"),
        "not-a-number",
    );
    let gap = sensor.sample(2);
    assert_eq!(gap.lost, 1);
    assert!(!gap.values.contains_key("throttle_events_delta"));
    throttle_cpu(&system, 0, 0, 0, 500, 5);
    let back = sensor.sample(3);
    assert!(
        !back.values.contains_key("throttle_events_delta"),
        "the gap must not be bridged"
    );
    throttle_cpu(&system, 0, 0, 0, 502, 5);
    assert_eq!(sensor.sample(4).values["throttle_events_delta"], 2.0);
    fs::remove_dir_all(&root).unwrap();
}
