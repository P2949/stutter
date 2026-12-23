//! The hard temperature ceiling as the probe reads it from files (PLAN BP-01, PL-01, Q-05).

use std::fs;

use super::*;

#[test]
fn a_temperature_crossing_the_ceiling_or_vanishing_stops_blocks_apply() {
    let root = tempfile::tempdir().unwrap();
    let write = |name: &str, value: &str| {
        let path = root.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value).unwrap();
    };
    write(
        "proc/pressure/memory",
        "some avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
    );
    write("proc/loadavg", "0.50 0.50 0.50 1/100 1\n");
    write("proc/stat", "cpu  1\ncpu0 1\ncpu1 1\n");
    write("sys/class/hwmon/hwmon0/name", "coretemp\n");
    write("sys/class/hwmon/hwmon0/temp1_input", "60000\n");
    write("sys/class/hwmon/hwmon1/name", "amdgpu\n");
    write("sys/class/hwmon/hwmon1/temp1_input", "55000\n");
    let monitor = SystemHealthMonitor::new(
        SystemHealthProbeRoot {
            proc_root: root.path().join("proc"),
            sys_root: root.path().join("sys"),
            disk_path: root.path().to_path_buf(),
        },
        SystemHealthThresholds {
            min_disk_available_bytes: 0,
            ..SystemHealthThresholds::default()
        },
    );
    let reason = || {
        let snapshot = monitor.probe();
        (snapshot.ok_for_apply, snapshot.reason_code)
    };
    assert_eq!(reason(), (true, None));

    // The game heats the machine past each ceiling while it runs.
    write("sys/class/hwmon/hwmon0/temp1_input", "90000\n");
    assert_eq!(reason(), (false, Some("cpu_overheated".to_owned())));
    write("sys/class/hwmon/hwmon0/temp1_input", "60000\n");
    let gpu_ceiling = SystemHealthThresholds::default().max_gpu_temp_millidegrees;
    write(
        "sys/class/hwmon/hwmon1/temp1_input",
        &gpu_ceiling.to_string(),
    );
    assert_eq!(reason(), (false, Some("gpu_overheated".to_owned())));

    // A sensor that stops reading is unknown, never cool.
    fs::remove_file(root.path().join("sys/class/hwmon/hwmon1/temp1_input")).unwrap();
    assert_eq!(
        reason(),
        (false, Some("instrumentation_probe_failed".to_owned()))
    );
}
