use super::*;

#[test]
fn a_reading_records_the_tuning_owners_and_the_hosts_cpu_time() {
    let root = tempfile::tempdir().unwrap();
    let write = |path: &str, text: &str| {
        let path = root.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let hwmon = root.path().join("sys/class/hwmon");
    std::fs::create_dir_all(&hwmon).unwrap();
    write(
        "proc/stat",
        "cpu  100 2 30 800 8 4 6 0 0 0\ncpu0 1 1 1 1 1 1 1 1\n",
    );
    write("proc/1/comm", "systemd\n");
    write("sys/kernel/sched_ext/state", "disabled\n");
    let quiet = read(&hwmon);
    assert_eq!(
        (quiet.cpu_busy_ticks, quiet.cpu_total_ticks),
        (Some(142), Some(950))
    );
    assert!(quiet.tuning_owners.is_some());
    write("proc/2/comm", "ananicy-cpp\n");
    let tuned = read(&hwmon);
    assert_ne!(tuned.tuning_owners, quiet.tuning_owners);
    // A tool that stays running and changes the GPU's cap, level or profile is a change too.
    write("sys/class/hwmon/hwmon0/name", "amdgpu\n");
    for (file, before, after) in [
        ("power1_cap", "300000000", "250000000"),
        ("device/power_dpm_force_performance_level", "auto", "high"),
        ("device/pp_power_profile_mode", "0 BOOTUP *", "1 3D *"),
    ] {
        let path = format!("sys/class/hwmon/hwmon0/{file}");
        write(&path, before);
        let was = read(&hwmon).tuning_owners;
        assert!(was.is_some());
        write(&path, after);
        assert_ne!(read(&hwmon).tuning_owners, was, "{file}");
    }
    // The game's own CPU time is read only for the very process that was attested.
    let stat = "7 (a) b) R 1 1 1 0 -1 0 0 0 0 0 30 12 0 0 20 0 1 0 555 0 0";
    write("proc/7/stat", stat);
    let proc_root = root.path().join("proc");
    assert_eq!(process_cpu_ticks(&proc_root, 7, 555), Some(42));
    assert_eq!(process_cpu_ticks(&proc_root, 7, 556), None);
    assert_eq!(process_cpu_ticks(&proc_root, 8, 555), None);

    // A confirmation is held to the owners its pilot ran under.
    let under = |owners: Option<u64>| {
        let at = ThermalReading {
            tuning_owners: owners,
            ..reading(55_000, 48_000)
        };
        Some(ThermalContext {
            start: at,
            end: at,
            limit: ThermalReading::default(),
        })
    };
    let frozen = band([under(Some(1)), under(Some(1))]).unwrap();
    assert!(frozen.admits(under(Some(1))));
    assert!(!frozen.admits(under(Some(2))));
    assert!(!frozen.admits(under(None)));
    assert!(band([under(Some(1)), under(Some(2))]).is_none());

    let attempt = |owners: Option<u64>| {
        let at = ThermalReading {
            tuning_owners: owners,
            ..reading(55_000, 48_000)
        };
        Some(ThermalContext {
            start: at,
            end: at,
            limit: ThermalReading::default(),
        })
    };
    let (a, b) = (quiet.tuning_owners, tuned.tuning_owners);
    assert_eq!(state(&[attempt(a), attempt(a)]), ThermalState::Consistent);
    assert_eq!(state(&[attempt(a), attempt(b)]), ThermalState::Drifted);
    assert_eq!(state(&[attempt(a), attempt(None)]), ThermalState::Unproven);
}

fn reading(cpu: i32, gpu: i32) -> ThermalReading {
    ThermalReading {
        cpu_mc: Some(cpu),
        gpu_mc: Some(gpu),
        ..Default::default()
    }
}

fn context(start: (i32, i32), end: (i32, i32)) -> Option<ThermalContext> {
    Some(ThermalContext {
        limit: ThermalReading::default(),
        start: reading(start.0, start.1),
        end: reading(end.0, end.1),
    })
}

fn hwmon(root: &Path, index: u32, name: &str, millidegrees: &str) {
    let dir = root.join(format!("hwmon{index}"));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::create_dir_all(dir.join("device")).unwrap();
    std::fs::write(dir.join("name"), format!("{name}\n")).unwrap();
    std::fs::write(dir.join("temp1_input"), format!("{millidegrees}\n")).unwrap();
}

#[test]
fn the_cpu_package_and_gpu_edge_are_read_from_hwmon_and_a_bad_reading_is_unknown() {
    let root = tempfile::tempdir().unwrap();
    hwmon(root.path(), 0, "nvme", "41000");
    hwmon(root.path(), 1, "coretemp", "52000");
    hwmon(root.path(), 2, "amdgpu", "47000");
    let got = read(root.path());
    assert_eq!((got.cpu_mc, got.gpu_mc), (Some(52_000), Some(47_000)));
    // A sensor that reports nonsense is unknown, never a temperature.
    hwmon(root.path(), 2, "amdgpu", "-5");
    assert_eq!(read(root.path()).gpu_mc, None);
    assert_eq!(
        read(&root.path().join("missing")),
        ThermalReading::default()
    );
}

#[test]
fn attempts_that_start_alike_and_end_cool_share_a_thermal_context() {
    let cool = [
        context((50_000, 45_000), (70_000, 60_000)),
        context((55_000, 47_000), (72_000, 62_000)),
    ];
    assert_eq!(state(&cool), ThermalState::Consistent);
    assert_eq!(state(&[None, None]), ThermalState::NotRecorded);
    assert_eq!(state(&[]), ThermalState::NotRecorded);
}

#[test]
fn a_hot_start_a_throttled_end_or_a_missing_record_is_not_one_comparison() {
    let hot_start = [
        context((45_000, 45_000), (70_000, 60_000)),
        context((70_000, 45_000), (72_000, 60_000)),
    ];
    assert_eq!(state(&hot_start), ThermalState::Drifted);
    let throttled = [
        context((50_000, 45_000), (70_000, 60_000)),
        context((50_000, 45_000), (96_000, 60_000)),
    ];
    assert_eq!(state(&throttled), ThermalState::Drifted);
    // Some attempts recorded one and some did not: unproven, never read as fine.
    assert_eq!(
        state(&[context((50_000, 45_000), (70_000, 60_000)), None]),
        ThermalState::Unproven
    );
    // A reading the host could not take is unknown, so the comparison is unproven.
    let blind = Some(ThermalContext {
        limit: ThermalReading::default(),
        start: ThermalReading {
            cpu_mc: Some(50_000),
            gpu_mc: None,
            ..Default::default()
        },
        end: reading(60_000, 60_000),
    });
    assert_eq!(state(&[blind, blind]), ThermalState::Unproven);
}

#[test]
fn the_ceiling_comes_from_the_sensors_own_critical_temperature() {
    let with_limit = |cpu_end: i32, cpu_crit: i32| {
        Some(ThermalContext {
            start: reading(50_000, 45_000),
            end: reading(cpu_end, 60_000),
            limit: ThermalReading {
                cpu_mc: Some(cpu_crit),
                gpu_mc: Some(110_000),
                ..Default::default()
            },
        })
    };
    // A CPU rated for 100 C is limited from 95 C; one rated for 85 C from 80 C.
    assert_eq!(
        state(&[with_limit(94_000, 100_000), with_limit(94_000, 100_000)]),
        ThermalState::Consistent
    );
    assert_eq!(
        state(&[with_limit(81_000, 85_000), with_limit(81_000, 85_000)]),
        ThermalState::Drifted
    );
}

#[test]
fn the_real_limits_are_read_from_temp1_crit() {
    let root = tempfile::tempdir().unwrap();
    hwmon(root.path(), 1, "coretemp", "52000");
    hwmon(root.path(), 2, "amdgpu", "47000");
    std::fs::write(root.path().join("hwmon1/temp1_crit"), "100000\n").unwrap();
    std::fs::write(root.path().join("hwmon2/temp1_crit"), "110000\n").unwrap();
    let got = read_limits(root.path());
    assert_eq!((got.cpu_mc, got.gpu_mc), (Some(100_000), Some(110_000)));
}

#[test]
fn a_confirmation_that_drifted_from_its_pilot_is_outside_the_frozen_band() {
    let at = |cpu: i32| {
        let start = ThermalReading {
            cpu_mc: Some(cpu),
            gpu_mc: Some(55_000),
            ..Default::default()
        };
        Some(ThermalContext {
            start,
            end: start,
            limit: ThermalReading::default(),
        })
    };
    let pilot = band([at(60_000), at(62_000)]).unwrap();
    assert_eq!(pilot.tolerance_mc, 4_000);
    assert!(pilot.admits(at(61_000)) && pilot.admits(at(64_000)));
    assert!(!pilot.admits(at(64_001)) && !pilot.admits(at(57_999)));
    // The named drift: piloted at 60 C, confirmation started at 70 C.
    assert!(!pilot.admits(at(70_000)));
    assert!(!pilot.admits(None));
    assert_eq!(band([at(60_000), None]), None);
}

#[test]
fn a_missing_end_temperature_leaves_the_study_unproven() {
    let mut blind_end = context((55_000, 48_000), (60_000, 50_000)).unwrap();
    blind_end.end.gpu_mc = None;
    let whole = context((55_000, 48_000), (60_000, 50_000));
    assert_eq!(state(&[whole, whole]), ThermalState::Consistent);
    assert_eq!(state(&[whole, Some(blind_end)]), ThermalState::Unproven);
}

#[test]
fn the_confirmation_tolerance_is_what_the_pilot_itself_showed() {
    let tight = band([
        context((55_000, 48_000), (60_000, 50_000)),
        context((55_500, 48_200), (60_000, 50_000)),
    ])
    .unwrap();
    assert_eq!(tight.tolerance_mc, 2_000);
    assert!(tight.admits(context((56_000, 48_500), (60_000, 50_000))));
    assert!(!tight.admits(context((60_000, 48_500), (60_000, 50_000))));
    let loose = band([
        context((50_000, 48_000), (60_000, 50_000)),
        context((58_000, 48_200), (60_000, 50_000)),
    ])
    .unwrap();
    assert_eq!(loose.tolerance_mc, 10_000);
}

fn named_hwmon(root: &std::path::Path, dir: &str, name: &str, temp: &str) {
    let path = root.join(dir);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::create_dir_all(path.join("device")).unwrap();
    std::fs::write(path.join("name"), name).unwrap();
    std::fs::write(path.join("temp1_input"), temp).unwrap();
}

#[test]
fn a_reading_carries_the_identity_of_its_sensor() {
    let root = tempfile::tempdir().unwrap();
    named_hwmon(root.path(), "hwmon1", "coretemp\n", "50000\n");
    named_hwmon(root.path(), "hwmon5", "amdgpu\n", "45000\n");
    let reading = read(root.path());
    assert_eq!(
        (reading.cpu_mc, reading.gpu_mc),
        (Some(50_000), Some(45_000))
    );
    assert!(reading.cpu_sensor.is_some() && reading.gpu_sensor.is_some());
    assert_ne!(reading.cpu_sensor, reading.gpu_sensor);
    assert_eq!(read(root.path()), reading, "identity is deterministic");
}

#[test]
fn two_gpus_make_the_gpu_reading_unknown_not_the_first_listed() {
    let root = tempfile::tempdir().unwrap();
    named_hwmon(root.path(), "hwmon1", "coretemp\n", "50000\n");
    named_hwmon(root.path(), "hwmon5", "amdgpu\n", "45000\n");
    named_hwmon(root.path(), "hwmon6", "amdgpu\n", "47000\n");
    // Distinct devices need distinct identities: give each a different channel label.
    std::fs::write(root.path().join("hwmon6/temp1_label"), "junction").unwrap();
    let reading = read(root.path());
    assert_eq!(reading.gpu_mc, None);
    assert_eq!(reading.gpu_sensor, None);
    assert_eq!(reading.cpu_mc, Some(50_000));
}

#[test]
fn readings_from_different_sensors_are_drift_even_with_equal_values() {
    let tagged = |sensor| {
        let mut r = reading(55_000, 50_000);
        r.cpu_sensor = Some(sensor);
        r.gpu_sensor = Some(9);
        r
    };
    let context = |cpu_sensor| {
        Some(ThermalContext {
            start: tagged(cpu_sensor),
            end: tagged(cpu_sensor),
            limit: ThermalReading::default(),
        })
    };
    assert_eq!(state(&[context(1), context(1)]), ThermalState::Consistent);
    assert_eq!(state(&[context(1), context(2)]), ThermalState::Drifted);
}

/// A45-10: the pilot's band names its sensors only when every start was read from the same identified ones, and a
/// confirmation read from a different sensor is not inside it.
#[test]
fn a_band_binds_the_pilots_sensors_and_rejects_a_different_sensor() {
    let context = |cpu_id: u64, gpu_id: u64| {
        let start = ThermalReading {
            cpu_mc: Some(51_000),
            gpu_mc: Some(45_500),
            cpu_sensor: Some(cpu_id),
            gpu_sensor: Some(gpu_id),
            cpu_policy: None,
            oom_kills: None,
            ..Default::default()
        };
        Some(ThermalContext {
            start,
            end: start,
            limit: ThermalReading::default(),
        })
    };
    let same = band([context(1, 2), context(1, 2)]).unwrap();
    assert_eq!((same.cpu_sensor, same.gpu_sensor), (Some(1), Some(2)));
    assert!(same.admits(context(1, 2)));
    assert!(
        !same.admits(context(1, 3)),
        "another GPU sensor at the same temperature"
    );
    assert!(
        !same.admits(context(9, 2)),
        "another CPU sensor at the same temperature"
    );
    // Pilot starts from different sensors are not comparable: there is no band (A48-04).
    assert_eq!(band([context(1, 2), context(5, 2)]), None);
}

/// A45-10: a matching sensor whose device cannot be identified, or whose reading is unreadable, makes its class unknown
/// instead of leaving another matching sensor to stand for it; a missing critical-temperature file is not that.
#[test]
fn an_unidentifiable_or_unreadable_matching_sensor_makes_its_class_unknown() {
    let root = tempfile::tempdir().unwrap();
    named_hwmon(root.path(), "hwmon1", "coretemp\n", "50000\n");
    named_hwmon(root.path(), "hwmon5", "amdgpu\n", "45000\n");
    assert_eq!(read(root.path()).gpu_mc, Some(45_000));
    // The device link cannot be resolved: the sensor has no identity to compare.
    std::fs::remove_dir(root.path().join("hwmon5/device")).unwrap();
    let reading = read(root.path());
    assert_eq!((reading.gpu_mc, reading.gpu_sensor), (None, None));
    assert_eq!(
        reading.cpu_mc,
        Some(50_000),
        "the other class is unaffected"
    );
    // A second amdgpu that reads fine does not stand in for the one that does not.
    named_hwmon(root.path(), "hwmon6", "amdgpu\n", "47000\n");
    assert_eq!(read(root.path()).gpu_mc, None);
    // A sensor without a critical-temperature file is the ordinary no-limit case.
    let other = tempfile::tempdir().unwrap();
    named_hwmon(other.path(), "hwmon1", "coretemp\n", "50000\n");
    assert_eq!(read_limits(other.path()).cpu_mc, None);
    assert_eq!(read(other.path()).cpu_mc, Some(50_000));
}

#[test]
fn the_gpu_hotspot_channel_is_held_to_its_own_limit() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("hwmon0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("name"), "amdgpu").unwrap();
    assert_eq!(junction(root.path()), Junction::NotReported);
    std::fs::write(dir.join("temp1_label"), "edge").unwrap();
    std::fs::write(dir.join("temp2_label"), "junction").unwrap();
    std::fs::write(dir.join("temp2_crit"), "110000").unwrap();
    assert_eq!(junction(root.path()), Junction::Unreadable);
    std::fs::write(dir.join("temp2_input"), "80000").unwrap();
    assert_eq!(junction(root.path()), Junction::Clear);
    std::fs::write(dir.join("temp2_input"), "106000").unwrap();
    assert_eq!(junction(root.path()), Junction::NearLimit);
    // The edge channel alone being hot is the band's business, not the hotspot's.
    std::fs::write(dir.join("temp1_input"), "99000").unwrap();
    std::fs::write(dir.join("temp2_input"), "80000").unwrap();
    assert_eq!(junction(root.path()), Junction::Clear);
}

/// The band also names the sensors' critical limits the pilot ran under: a confirmation under a different limit is not
/// the same experiment (A45-10); a pilot whose attempts disagreed freezes no band at all (below).
#[test]
fn a_confirmation_under_a_different_critical_limit_is_outside_the_band() {
    let limited = |cpu: i32, gpu: i32| {
        let mut context = context((50_000, 45_000), (52_000, 46_000)).unwrap();
        context.limit = reading(cpu, gpu);
        Some(context)
    };
    let frozen = band([limited(95_000, 100_000), limited(95_000, 100_000)]).unwrap();
    assert_eq!(
        (frozen.cpu_limit_mc, frozen.gpu_limit_mc),
        (Some(95_000), Some(100_000))
    );
    assert!(frozen.admits(limited(95_000, 100_000)));
    assert!(!frozen.admits(limited(90_000, 100_000)));
    assert!(!frozen.admits(limited(95_000, 105_000)));
    assert!(!frozen.admits(context((50_000, 45_000), (52_000, 46_000))));
}

/// Pilot attempts that ran under different critical limits are not one comparison: no band is frozen, rather than a band
/// that silently forgets its limits (A47-03). Attempts with no recorded limits (a legacy pilot) still freeze one.
#[test]
fn a_pilot_under_mixed_critical_limits_freezes_no_band() {
    let with = |cpu: i32| {
        let mut context = context((50_000, 45_000), (52_000, 46_000)).unwrap();
        context.limit = reading(cpu, 100_000);
        Some(context)
    };
    assert!(band([with(95_000), with(90_000)]).is_none());
    let plain = || context((50_000, 45_000), (52_000, 46_000));
    assert!(
        band([with(95_000), plain()]).is_none(),
        "known and unknown limits do not mix"
    );
    let legacy = band([plain(), plain()]).unwrap();
    assert_eq!((legacy.cpu_limit_mc, legacy.gpu_limit_mc), (None, None));
}

/// A CPU frequency policy that differs between attempts splits the study (PLAN 5.17); current frequencies are
/// not policy, and a reading taken without a policy is not the same as an unchanged one.
#[test]
fn a_changed_frequency_policy_is_a_drifted_study_and_an_unread_one_is_unproven() {
    let sys = tempfile::tempdir().unwrap();
    let hwmon = sys.path().join("class/hwmon");
    std::fs::create_dir_all(&hwmon).unwrap();
    assert_eq!(read(&hwmon).cpu_policy, None);
    let cpu = sys.path().join("devices/system/cpu");
    let policy = cpu.join("cpufreq/policy0");
    std::fs::create_dir_all(&policy).unwrap();
    std::fs::create_dir_all(cpu.join("intel_pstate")).unwrap();
    std::fs::write(policy.join("scaling_governor"), "powersave\n").unwrap();
    std::fs::write(
        policy.join("energy_performance_preference"),
        "balance_performance\n",
    )
    .unwrap();
    std::fs::write(cpu.join("intel_pstate/no_turbo"), "0\n").unwrap();
    let before = read(&hwmon).cpu_policy;
    assert!(before.is_some());
    std::fs::write(policy.join("scaling_cur_freq"), "4400000\n").unwrap();
    assert_eq!(read(&hwmon).cpu_policy, before);
    for (file, value) in [
        (
            policy.join("energy_performance_preference"),
            "performance\n",
        ),
        (cpu.join("intel_pstate/no_turbo"), "1\n"),
    ] {
        let was = read(&hwmon).cpu_policy;
        std::fs::write(file, value).unwrap();
        assert_ne!(read(&hwmon).cpu_policy, was);
    }

    let under = |start: Option<u64>, end: Option<u64>| {
        let at = |cpu_policy| ThermalReading {
            cpu_mc: Some(50_000),
            gpu_mc: Some(45_000),
            cpu_policy,
            ..Default::default()
        };
        Some(ThermalContext {
            start: at(start),
            end: at(end),
            limit: ThermalReading::default(),
        })
    };
    let one = under(Some(1), Some(1));
    assert_eq!(state(&[one, one]), ThermalState::Consistent);
    assert_eq!(
        state(&[one, under(Some(2), Some(2))]),
        ThermalState::Drifted
    );
    // Switched at launch in every attempt alike is one condition; an attempt that ended elsewhere is not.
    let switched = under(Some(1), Some(2));
    assert_eq!(state(&[switched, switched]), ThermalState::Consistent);
    assert_eq!(state(&[switched, one]), ThermalState::Drifted);
    assert_eq!(state(&[one, under(None, None)]), ThermalState::Unproven);
    // Results recorded before the field keep their meaning.
    let older = under(None, None);
    assert_eq!(state(&[older, older]), ThermalState::Consistent);
    // A confirmation must launch under the policy its pilot froze.
    let frozen = band([one, one]).unwrap();
    assert!(frozen.admits(one));
    assert!(!frozen.admits(under(Some(2), Some(2))));
    assert!(!frozen.admits(older));
    assert_eq!(band([one, under(Some(2), Some(2))]), None);
}

/// A process killed for memory while an attempt ran is not the same condition (PLAN 5.20).
#[test]
fn an_oom_kill_during_an_attempt_is_a_drifted_study() {
    let root = tempfile::tempdir().unwrap();
    let hwmon = root.path().join("sys/class/hwmon");
    std::fs::create_dir_all(&hwmon).unwrap();
    assert_eq!(read(&hwmon).oom_kills, None);
    std::fs::create_dir_all(root.path().join("proc")).unwrap();
    std::fs::write(root.path().join("proc/vmstat"), "pgfault 9\noom_kill 3\n").unwrap();
    assert_eq!(read(&hwmon).oom_kills, Some(3));

    let during = |start: Option<u64>, end: Option<u64>| {
        let at = |oom_kills| ThermalReading {
            cpu_mc: Some(50_000),
            gpu_mc: Some(45_000),
            oom_kills,
            ..Default::default()
        };
        Some(ThermalContext {
            start: at(start),
            end: at(end),
            limit: ThermalReading::default(),
        })
    };
    // Kills that happened before or between attempts do not count against one.
    let quiet = [during(Some(3), Some(3)), during(Some(5), Some(5))];
    assert_eq!(state(&quiet), ThermalState::Consistent);
    assert_eq!(state(&[during(Some(3), Some(4))]), ThermalState::Drifted);
    assert_eq!(state(&[during(Some(3), None)]), ThermalState::Unproven);
}
