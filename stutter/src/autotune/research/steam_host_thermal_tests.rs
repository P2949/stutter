use super::*;

/// An attempt starts only once the machine is inside the band the study froze and has held steady; a hot machine, an
/// unreadable one, and a machine with no band to hold are each decided without launching anything.
#[test]
fn no_attempt_starts_until_the_machine_is_inside_the_frozen_band_and_steady() {
    let hwmon = tempfile::tempdir().unwrap();
    let write = |cpu: &str, gpu: &str| {
        for (index, (name, value)) in [("coretemp", cpu), ("amdgpu", gpu)].into_iter().enumerate() {
            let dir = hwmon.path().join(format!("hwmon{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(dir.join("device")).unwrap();
            std::fs::write(dir.join("name"), name).unwrap();
            std::fs::write(dir.join("temp1_input"), value).unwrap();
        }
    };
    let band = crate::autotune::research::thermal::ThermalBand {
        cpu_low_mc: 50_000,
        cpu_high_mc: 52_000,
        gpu_low_mc: 45_000,
        gpu_high_mc: 46_000,
        tolerance_mc: 4_000,
        cpu_sensor: None,
        gpu_sensor: None,
        cpu_limit_mc: None,
        gpu_limit_mc: None,
    };
    let mut host = host(vec![]);
    host.hwmon_root = hwmon.path().to_path_buf();
    // A host nobody installed a gate on admits; the study driver always installs one.
    write("80000", "70000");
    assert!(host.safe_window());
    unspaced(&mut host, Some(band));
    // Hot: not admitted, however often it is asked.
    assert!(!host.safe_window());
    assert!(!host.safe_window());
    // Inside the band but not yet steady for three readings, then admitted.
    write("51000", "45500");
    assert!(!host.safe_window());
    assert!(!host.safe_window());
    assert!(host.safe_window());
    // Admission is spent by the attempt it admitted: the next one settles for itself.
    assert!(!host.safe_window());
    // Unreadable sensors are never read as cool.
    std::fs::remove_dir_all(hwmon.path().join("hwmon1")).unwrap();
    assert!(!host.safe_window());
    // No band is not no thermal check: unreadable sensors still defer, and readable steady ones are admitted.
    unspaced(&mut host, None);
    assert!(!host.safe_window());
    write("51000", "45500");
    assert!(!host.safe_window());
    assert!(!host.safe_window());
    assert!(host.safe_window());
}

/// A wait that spends its whole budget without settling is a finished answer for the study: the host reports it as
/// terminal with its typed reason and never admits afterwards, even if the machine later cools into the band.
#[test]
fn a_thermal_wait_that_never_settles_is_terminal_with_its_typed_reason() {
    let hwmon = tempfile::tempdir().unwrap();
    let write = |cpu: &str, gpu: &str| {
        for (index, (name, value)) in [("coretemp", cpu), ("amdgpu", gpu)].into_iter().enumerate() {
            let dir = hwmon.path().join(format!("hwmon{index}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::create_dir_all(dir.join("device")).unwrap();
            std::fs::write(dir.join("name"), name).unwrap();
            std::fs::write(dir.join("temp1_input"), value).unwrap();
        }
    };
    let band = crate::autotune::research::thermal::ThermalBand {
        cpu_low_mc: 50_000,
        cpu_high_mc: 52_000,
        gpu_low_mc: 45_000,
        gpu_high_mc: 46_000,
        tolerance_mc: 4_000,
        cpu_sensor: None,
        gpu_sensor: None,
        cpu_limit_mc: None,
        gpu_limit_mc: None,
    };
    let mut host = host(vec![]);
    host.hwmon_root = hwmon.path().to_path_buf();
    host.set_thermal_band(Some(band));
    // A budget already spent: the first look at a hot machine is the last.
    host.thermal_gate = Some(
        crate::autotune::research::thermal_admission::ThermalGate::new(
            Some(band),
            crate::autotune::research::thermal_admission::StabilizationBudget::new(
                std::time::Duration::from_millis(1),
                3,
                1_500,
            )
            .unwrap(),
        ),
    );
    write("80000", "70000");
    assert!(!host.safe_window());
    assert_eq!(host.thermal_terminal(), None, "still within its budget");
    std::thread::sleep(std::time::Duration::from_millis(5));
    assert!(!host.safe_window());
    assert_eq!(host.thermal_terminal(), Some("ThermalDidNotSettle"));
    // Late return inside the band does not reopen a study that was already given its answer.
    write("51000", "45500");
    for _ in 0..5 {
        assert!(!host.safe_window());
    }
    // A new study (a new frozen band) starts its own wait.
    host.set_thermal_band(Some(band));
    assert_eq!(host.thermal_terminal(), None);
}

/// The production budget spaces its steadiness readings in time; these cases poll in a tight loop, so they run the same
/// gate with the spacing removed (the spacing itself is tested on the gate).
fn unspaced(
    host: &mut SteamAttemptHost<Port>,
    band: Option<crate::autotune::research::thermal::ThermalBand>,
) {
    use crate::autotune::research::thermal_admission::{
        SETTLE_BUDGET, StabilizationBudget, ThermalGate,
    };
    host.set_thermal_band(band);
    host.thermal_gate = Some(ThermalGate::new(
        band,
        StabilizationBudget {
            steady_spacing: std::time::Duration::ZERO,
            ..SETTLE_BUDGET
        },
    ));
}

/// The port repeats a thermal read after its slow health verification: the closure the host hands over agrees with the
/// dispatch-time check while the machine is inside the band and refuses, with a typed code, once it has left it (A46-06).
#[test]
fn the_port_is_handed_a_thermal_read_that_refuses_once_the_machine_leaves_the_band() {
    let hwmon = tempfile::tempdir().unwrap();
    let write = |cpu: &str, gpu: &str| {
        for (index, (name, value)) in [("coretemp", cpu), ("amdgpu", gpu)].into_iter().enumerate() {
            let dir = hwmon.path().join(format!("hwmon{index}"));
            std::fs::create_dir_all(dir.join("device")).unwrap();
            std::fs::write(dir.join("name"), name).unwrap();
            std::fs::write(dir.join("temp1_input"), value).unwrap();
        }
    };
    let band = crate::autotune::research::thermal::ThermalBand {
        cpu_low_mc: 50_000,
        cpu_high_mc: 52_000,
        gpu_low_mc: 45_000,
        gpu_high_mc: 46_000,
        tolerance_mc: 4_000,
        cpu_sensor: None,
        gpu_sensor: None,
        cpu_limit_mc: None,
        gpu_limit_mc: None,
    };
    let mut host = host(vec![]);
    host.hwmon_root = hwmon.path().to_path_buf();
    unspaced(&mut host, Some(band));
    write("51000", "45500");
    launch(&mut host);
    let recheck = host
        .port
        .recheck
        .take()
        .expect("the host hands the port a read");
    assert_eq!(recheck(), None);
    write("80000", "70000");
    assert!(recheck().is_some());
}
