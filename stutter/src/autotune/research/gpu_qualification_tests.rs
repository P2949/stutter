use super::*;

const NOW: u64 = 1_800_000_000;

pub(super) fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A fake sysfs `device` directory with the stable fields of a tuned card.
pub(crate) fn device(root: &Path, voltage: &str) -> PathBuf {
    let device = root.join("0000:03:00.0");
    put(&device.join("vendor"), "0x1002\n");
    put(&device.join("device"), "0x7550\n");
    put(&device.join("subsystem_vendor"), "0x1025\n");
    put(&device.join("subsystem_device"), "0x187a\n");
    put(&device.join("vbios_version"), "113-EXT115437-100\n");
    put(&device.join("power_dpm_force_performance_level"), "auto\n");
    put(
        &device.join("pp_power_profile_mode"),
        "PROFILE_INDEX(NAME)\n 0 BOOTUP_DEFAULT*:\n 2   POWER_SAVING:\n",
    );
    set_voltage(&device, voltage);
    put(&device.join("hwmon/hwmon5/power1_cap"), "340000000\n");
    put(
        &device.join("hwmon/hwmon5/power1_cap_default"),
        "340000000\n",
    );
    let fan = device.join("gpu_od/fan_ctrl");
    put(
        &fan.join("acoustic_limit_rpm_threshold"),
        "OD_ACOUSTIC_LIMIT:\n3750\nOD_RANGE:\nACOUSTIC_LIMIT: 500 4350\n",
    );
    put(
        &fan.join("acoustic_target_rpm_threshold"),
        "OD_ACOUSTIC_TARGET:\n2000\nOD_RANGE:\nACOUSTIC_TARGET: 500 4350\n",
    );
    set_fan_curve(&device, "0: 30C 20%\n1: 40C 30%\n2: 45C 50%\n");
    put(
        &fan.join("fan_minimum_pwm"),
        "FAN_MINIMUM_PWM:\n20\nOD_RANGE:\nMINIMUM_PWM: 20 100\n",
    );
    put(
        &fan.join("fan_target_temperature"),
        "FAN_TARGET_TEMPERATURE:\n85\nOD_RANGE:\nTARGET_TEMPERATURE: 25 105\n",
    );
    put(
        &fan.join("fan_zero_rpm_enable"),
        "FAN_ZERO_RPM_ENABLE:\n1\nOD_RANGE:\nZERO_RPM_ENABLE: 0 1\n",
    );
    for (name, value) in [
        ("temp1_crit", "100000"),
        ("temp1_emergency", "105000"),
        ("temp2_crit", "105000"),
        ("temp2_emergency", "110000"),
        ("temp3_crit", "100000"),
        ("temp3_emergency", "105000"),
    ] {
        put(
            &device.join("hwmon/hwmon5").join(name),
            &format!("{value}\n"),
        );
    }
    device
}

fn set_fan_curve(device: &Path, rows: &str) {
    put(
        &device.join("gpu_od/fan_ctrl/fan_curve"),
        &format!("OD_FAN_CURVE:\n{rows}OD_RANGE:\nFAN_CURVE(fan speed): 20% 100%\n"),
    );
}

fn set_voltage(device: &Path, voltage: &str) {
    put(
        &device.join("pp_od_clk_voltage"),
        &format!(
            "OD_SCLK_OFFSET:\n0Mhz\nOD_MCLK:\n0: 97Mhz\nOD_VDDGFX_OFFSET:\n{voltage}\nOD_RANGE:\n"
        ),
    );
}

/// The running kernel: the guard's gate reads it live, so a receipt that is to match must name it.
fn kernel() -> String {
    let release = std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default();
    release.trim().to_owned()
}

fn identity(device: &Path) -> ConfigIdentity {
    capture_identity(device, &kernel(), BTreeMap::new()).unwrap()
}

/// The workload the fixture's receipt covers: runs of 90 s.
pub(crate) fn envelope() -> Envelope {
    Envelope {
        game_app_id: 1_091_500,
        game_build: "27201887".into(),
        proton_sources: vec!["ge".into(), "cachy_os".into()],
        max_attempt_seconds: 90,
        long_session: false,
    }
}

pub(crate) struct Fixture {
    pub(crate) root: tempfile::TempDir,
    pub(crate) device: PathBuf,
    pub(crate) evidence: PathBuf,
}

pub(crate) fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let device = device(root.path(), "0mV");
    let evidence = root.path().join("evidence");
    std::fs::create_dir_all(&evidence).unwrap();
    Fixture {
        root,
        device,
        evidence,
    }
}

/// A benchmark summary like the game writes: `time` seconds at `fps`.
pub(crate) fn summary(time: f64, fps: f64) -> String {
    serde_json::json!({
        "RootType": "worldBenchmarkSummary",
        "Data": {
            "gameVersion": "2.51",
            "gpuName": "AMD Radeon RX 9070 XT (RADV GFX1201)",
            "renderWidth": 3440,
            "renderHeight": 1440,
            "averageFps": fps,
            "minFps": fps - 5.0,
            "maxFps": fps + 10.0,
            "time": time,
            "frameNumber": (time * fps).round() as u64,
            "unrelatedField": [1, 2, 3]
        }
    })
    .to_string()
}

fn run_record(fx: &Fixture, n: usize, body: &str, base: u64) -> RunRecord {
    let name = format!("run-{n}.json");
    std::fs::write(fx.evidence.join(&name), body).unwrap();
    RunRecord {
        id: format!("r{n}"),
        stratum: "native-benchmark".into(),
        boot_id: "255a1b3b-5f48-4bcb-b296-8a1ba23e2583".into(),
        started_unix: base - 5000 + (n as u64) * 100,
        ended_unix: base - 5000 + (n as u64) * 100 + 90,
        clean: true,
        evidence_file: name,
        evidence_sha256: stutter_core::hash::sha256_hex(body.as_bytes()),
        facts: None,
    }
}

fn receipt(fx: &Fixture) -> Receipt {
    receipt_of(fx, &summary(60.0, 58.0))
}

fn receipt_of(fx: &Fixture, body: &str) -> Receipt {
    receipt_at(fx, body, NOW)
}

/// A complete receipt whose clock is `base` (guard tests judge freshness against the real clock).
pub(crate) fn receipt_at(fx: &Fixture, body: &str, base: u64) -> Receipt {
    let runs = (0..MIN_CLEAN_RUNS)
        .map(|n| run_record(fx, n, body, base))
        .collect();
    Receipt {
        schema: SCHEMA_VERSION,
        procedure: PROCEDURE_VERSION,
        created_unix: base - 60,
        config: identity(&fx.device),
        config_fingerprint: String::new(),
        envelope: Envelope {
            max_attempt_seconds: 0,
            ..envelope()
        },
        runs,
        sustained_seconds: MIN_SUSTAINED_SECONDS,
        journal: JournalCoverage {
            from_unix: base - 6000,
            to_unix: base - 10,
            readable: true,
            fatal_events: 0,
        },
        restore_proven: true,
        claimed_outcome: "passed".into(),
        record_sha256: String::new(),
    }
    .seal()
}

fn quiet(_from: u64) -> Result<u32, ()> {
    Ok(0)
}

fn verify_with(
    fx: &Fixture,
    receipt: &Receipt,
    wanted: Option<&Envelope>,
    mut replay: impl FnMut(u64) -> Result<u32, ()>,
) -> Status {
    let bytes = serde_json::to_vec(receipt).unwrap();
    verify(
        Some(&bytes),
        &Ok(identity(&fx.device)),
        NOW,
        &fx.evidence,
        wanted,
        &mut replay,
    )
}

fn check(fx: &Fixture, receipt: &Receipt) -> Status {
    verify_with(fx, receipt, Some(&envelope()), quiet)
}

fn config_only(
    bytes: Option<&[u8]>,
    current: &Result<ConfigIdentity, IdentityError>,
    fx: &Fixture,
) -> Status {
    verify(bytes, current, NOW, &fx.evidence, None, &mut quiet)
}

#[test]
fn a_complete_receipt_for_the_current_configuration_qualifies() {
    let fx = fixture();
    assert_eq!(check(&fx, &receipt(&fx)), Status::Qualified);
}

#[test]
fn identity_reads_stable_settings_and_ignores_dynamic_readings() {
    let fx = fixture();
    let first = identity(&fx.device);
    assert_eq!(first.voltage_offset_mv, 0);
    assert_eq!(first.power_cap_default_uw, 340_000_000);
    assert_eq!(first.active_power_profile, "0 BOOTUP_DEFAULT :");
    // A temperature, clock or load file is not part of the identity: adding one changes nothing.
    put(&fx.device.join("hwmon/hwmon5/temp1_input"), "91000\n");
    put(&fx.device.join("gpu_busy_percent"), "99\n");
    assert_eq!(identity(&fx.device).fingerprint(), first.fingerprint());
}

#[test]
fn an_unreadable_required_setting_is_an_error_not_a_zero() {
    let fx = fixture();
    std::fs::remove_file(fx.device.join("hwmon/hwmon5/power1_cap")).unwrap();
    assert!(capture_identity(&fx.device, &kernel(), BTreeMap::new()).is_err());
    let fx = fixture();
    put(
        &fx.device.join("pp_od_clk_voltage"),
        "OD_SCLK_OFFSET:\n0Mhz\n",
    );
    assert_eq!(
        capture_identity(&fx.device, &kernel(), BTreeMap::new()),
        Err(IdentityError::Malformed("OD_VDDGFX_OFFSET"))
    );
    assert!(capture_identity(&fx.device, "", BTreeMap::new()).is_err());
    // A fan control that cannot be read is an error too: a configuration without its fan curve is unnamed.
    let fx = fixture();
    std::fs::remove_file(fx.device.join("gpu_od/fan_ctrl/fan_curve")).unwrap();
    assert_eq!(
        capture_identity(&fx.device, &kernel(), BTreeMap::new()),
        Err(IdentityError::Missing("fan_curve"))
    );
}

#[test]
fn a_changed_offset_cap_profile_driver_or_kernel_is_drift() {
    let fx = fixture();
    let sealed = receipt(&fx);
    set_voltage(&fx.device, "-120mV");
    assert_eq!(check(&fx, &sealed), Status::ConfigDrift);
    set_voltage(&fx.device, "0mV");
    assert_eq!(check(&fx, &sealed), Status::Qualified);
    put(&fx.device.join("hwmon/hwmon5/power1_cap"), "238000000\n");
    assert_eq!(check(&fx, &sealed), Status::ConfigDrift);
    put(&fx.device.join("hwmon/hwmon5/power1_cap"), "340000000\n");
    put(
        &fx.device.join("pp_power_profile_mode"),
        " 0 BOOTUP_DEFAULT:\n 2   POWER_SAVING*:\n",
    );
    assert_eq!(check(&fx, &sealed), Status::ConfigDrift);
    // A new kernel or graphics driver is a different configuration.
    let bytes = serde_json::to_vec(&sealed).unwrap();
    put(
        &fx.device.join("pp_power_profile_mode"),
        " 0 BOOTUP_DEFAULT*:\n 2   POWER_SAVING:\n",
    );
    let new_kernel = capture_identity(&fx.device, "6.19.0", BTreeMap::new());
    assert_eq!(
        config_only(Some(&bytes), &new_kernel, &fx),
        Status::ConfigDrift
    );
    let mut software = BTreeMap::new();
    software.insert("graphics".to_owned(), "mesa-26.3.0".to_owned());
    let new_driver = capture_identity(&fx.device, &kernel(), software);
    assert_eq!(
        config_only(Some(&bytes), &new_driver, &fx),
        Status::ConfigDrift
    );
}

#[test]
fn a_changed_fan_curve_limit_or_zero_rpm_mode_is_drift() {
    let fx = fixture();
    let sealed = receipt(&fx);
    set_fan_curve(&fx.device, "0: 30C 20%\n1: 40C 30%\n2: 45C 20%\n");
    assert_eq!(check(&fx, &sealed), Status::ConfigDrift, "fan curve");
    set_fan_curve(&fx.device, "0: 30C 20%\n1: 40C 30%\n2: 45C 50%\n");
    assert_eq!(check(&fx, &sealed), Status::Qualified);
    for (file, value) in [
        (
            "gpu_od/fan_ctrl/fan_zero_rpm_enable",
            "FAN_ZERO_RPM_ENABLE:\n0\n",
        ),
        (
            "gpu_od/fan_ctrl/fan_target_temperature",
            "FAN_TARGET_TEMPERATURE:\n95\n",
        ),
        ("hwmon/hwmon5/temp1_crit", "110000\n"),
    ] {
        let original = std::fs::read_to_string(fx.device.join(file)).unwrap();
        put(&fx.device.join(file), value);
        assert_eq!(check(&fx, &sealed), Status::ConfigDrift, "{file}");
        put(&fx.device.join(file), &original);
    }
    // The hardware's own range text is not a setting.
    put(
        &fx.device.join("gpu_od/fan_ctrl/fan_minimum_pwm"),
        "FAN_MINIMUM_PWM:\n20\nOD_RANGE:\nMINIMUM_PWM: 25 100\n",
    );
    assert_eq!(check(&fx, &sealed), Status::Qualified);
}

#[test]
fn a_receipt_that_never_bound_the_thermal_controls_is_not_enough() {
    let fx = fixture();
    let mut unbound = receipt(&fx);
    unbound.config.thermal.clear();
    assert_eq!(
        check(&fx, &unbound.seal()),
        Status::InsufficientEvidence("thermal controls were not bound to the qualification")
    );
}

#[test]
fn the_software_identity_is_read_each_time_it_is_asked() {
    let fx = fixture();
    let gate = Gate {
        receipt_path: fx.root.path().join(RECEIPT_FILE),
        evidence_dir: fx.evidence.clone(),
        device: fx.device.clone(),
        software: None,
    };
    // A gate that is not given a fixed identity reads the running system's every time, so a driver
    // swapped under a long-lived process shows as a changed identity rather than the one cached at start.
    let first = gate.current_identity().unwrap().software;
    assert_eq!(first, software_identity());
}

#[test]
fn a_replaced_device_is_not_the_qualified_device() {
    let fx = fixture();
    let sealed = receipt(&fx);
    put(&fx.device.join("device"), "0x7551\n");
    assert_eq!(check(&fx, &sealed), Status::ConfigDrift);
}

#[test]
fn an_unreadable_current_configuration_is_never_qualified() {
    let fx = fixture();
    let bytes = serde_json::to_vec(&receipt(&fx)).unwrap();
    let broken = Err(IdentityError::Missing("power1_cap"));
    assert!(matches!(
        config_only(Some(&bytes), &broken, &fx),
        Status::CurrentConfigUnreadable(_)
    ));
}

#[test]
fn missing_garbage_old_schema_and_failed_receipts_are_refused() {
    let fx = fixture();
    let ok = Ok(identity(&fx.device));
    assert_eq!(config_only(None, &ok, &fx), Status::Missing);
    assert_eq!(config_only(Some(b"not json"), &ok, &fx), Status::Unreadable);
    let mut old = receipt(&fx);
    old.schema = 0;
    assert_eq!(check(&fx, &old.seal()), Status::SchemaMismatch);
    let mut failed = receipt(&fx);
    failed.claimed_outcome = "failed".into();
    assert_eq!(check(&fx, &failed.seal()), Status::ClaimedFailure);
}

#[test]
fn an_edited_or_self_issued_favourable_receipt_is_forged() {
    let fx = fixture();
    let mut edited = receipt(&fx);
    edited.journal.fatal_events = 0;
    edited.runs.pop();
    // Edited after sealing: the record hash no longer matches.
    assert_eq!(check(&fx, &edited), Status::Forged);
    // A claim that disagrees with its own fingerprint.
    let mut swapped = receipt(&fx);
    swapped.config.voltage_offset_mv = -150;
    assert_eq!(check(&fx, &swapped), Status::Forged);
    // Duplicate run identities inflate the count.
    let mut duplicated = receipt(&fx);
    duplicated.runs[1].id = duplicated.runs[0].id.clone();
    assert_eq!(check(&fx, &duplicated.seal()), Status::Forged);
}

#[test]
fn a_claim_beyond_what_the_raw_evidence_shows_is_overclaimed() {
    let fx = fixture();
    let mut inflated = receipt(&fx);
    inflated.sustained_seconds = 3600;
    assert_eq!(check(&fx, &inflated.seal()), Status::Overclaimed);
    let mut longer = receipt(&fx);
    longer.envelope.max_attempt_seconds = 3600;
    assert_eq!(check(&fx, &longer.seal()), Status::Overclaimed);
}

#[test]
fn a_stale_receipt_and_one_from_the_future_are_refused() {
    let fx = fixture();
    let mut old = receipt(&fx);
    old.created_unix = NOW - FRESHNESS_SECONDS - 1;
    assert_eq!(check(&fx, &old.seal()), Status::Stale);
    let mut future = receipt(&fx);
    future.created_unix = NOW + 10;
    assert_eq!(check(&fx, &future.seal()), Status::Stale);
}

#[test]
fn a_workload_outside_the_tested_envelope_is_not_covered() {
    let fx = fixture();
    let sealed = receipt(&fx);
    let outside = |edit: &dyn Fn(&mut Envelope)| {
        let mut wanted = envelope();
        edit(&mut wanted);
        verify_with(&fx, &sealed, Some(&wanted), quiet)
    };
    assert_eq!(
        outside(&|e| e.game_build = "28000000".into()),
        Status::OutsideEnvelope
    );
    assert_eq!(outside(&|e| e.game_app_id = 7), Status::OutsideEnvelope);
    // A tool the receipt never measured is covered by the authorized envelope, not by the qualification.
    assert_eq!(
        outside(&|e| e.proton_sources = vec!["em".into()]),
        Status::Qualified
    );
    assert_eq!(
        outside(&|e| e.proton_sources = Vec::new()),
        Status::OutsideEnvelope,
        "no named tool is not a covered tool"
    );
    // A soak without proven continuous exposure, or an unstated deadline, is not covered; an ordinary long deadline is.
    assert_eq!(outside(&|e| e.max_attempt_seconds = 600), Status::Qualified);
    assert_eq!(outside(&|e| e.long_session = true), Status::OutsideEnvelope);
    assert_eq!(
        outside(&|e| e.max_attempt_seconds = 0),
        Status::OutsideEnvelope
    );
    // A subset of the tested tools, within the tested length, is covered.
    assert_eq!(
        outside(&|e| e.proton_sources = vec!["ge".into()]),
        Status::Qualified
    );
}

type Case = (&'static str, Box<dyn Fn(&mut Receipt)>);

#[test]
fn every_criterion_is_recomputed_from_the_receipt() {
    let fx = fixture();
    let cases: Vec<Case> = vec![
        (
            "too few launches",
            Box::new(|r| {
                r.runs.pop();
            }),
        ),
        (
            "a launch is outside the journal coverage",
            Box::new(|r| r.runs[0].started_unix = 1),
        ),
        (
            "a launch has no workload stratum",
            Box::new(|r| r.runs[0].stratum = String::new()),
        ),
        (
            "restoration not proven",
            Box::new(|r| r.restore_proven = false),
        ),
        (
            "a launch window or boot is invalid",
            Box::new(|r| r.runs[2].boot_id = String::new()),
        ),
        (
            "a launch window or boot is invalid",
            Box::new(|r| r.runs[2].boot_id = "boot-a".into()),
        ),
        (
            "launch windows overlap",
            Box::new(|r| {
                r.runs[1].started_unix = r.runs[0].started_unix + 10;
                r.runs[1].ended_unix = r.runs[1].started_unix + 90;
            }),
        ),
    ];
    for (reason, edit) in cases {
        let mut candidate = receipt(&fx);
        edit(&mut candidate);
        assert_eq!(
            check(&fx, &candidate.seal()),
            Status::InsufficientEvidence(reason),
            "{reason}"
        );
    }
}

#[test]
fn sustained_exposure_is_measured_from_the_evidence_not_claimed() {
    let fx = fixture();
    // Five 30 s benchmarks are 150 s of exposure whatever the receipt says.
    let short = receipt_of(&fx, &summary(30.0, 58.0));
    assert_eq!(
        check(&fx, &short),
        Status::InsufficientEvidence("measured sustained exposure too short")
    );
}

#[test]
fn the_journal_is_replayed_and_an_event_or_an_unreadable_journal_withdraws_the_qualification() {
    let fx = fixture();
    let sealed = receipt(&fx);
    // The receipt says no fatal event; the replayed journal is what counts.
    assert_eq!(
        verify_with(&fx, &sealed, Some(&envelope()), |_| Ok(1)),
        Status::InsufficientEvidence("the journal holds a GPU fault event")
    );
    assert_eq!(
        verify_with(&fx, &sealed, Some(&envelope()), |_| Err(())),
        Status::InsufficientEvidence("the journal could not be replayed")
    );
    // The replay is asked from the start of the qualification window.
    let mut asked = None;
    let _ = verify_with(&fx, &sealed, Some(&envelope()), |from| {
        asked = Some(from);
        Ok(0)
    });
    assert_eq!(asked, Some(NOW - 6000));
}

#[test]
fn a_run_recorded_unclean_never_qualifies() {
    let fx = fixture();
    let mut unclean = receipt(&fx);
    unclean.runs[3].clean = false;
    assert_eq!(
        check(&fx, &unclean.seal()),
        Status::InsufficientEvidence("a launch is recorded unclean")
    );
}

#[test]
fn evidence_that_hashes_correctly_but_is_not_a_consistent_typed_summary_is_refused() {
    let fx = fixture();
    // Untyped content whose hash the receipt faithfully records.
    let untyped = receipt_of(&fx, "{\"run\":1}");
    assert_eq!(
        check(&fx, &untyped),
        Status::InsufficientEvidence("raw evidence is not a typed benchmark summary")
    );
    // Frames, time and average that do not belong together.
    let mut value: serde_json::Value = serde_json::from_str(&summary(60.0, 58.0)).unwrap();
    value["Data"]["frameNumber"] = serde_json::json!(10);
    let inconsistent = receipt_of(&fx, &value.to_string());
    assert_eq!(
        check(&fx, &inconsistent),
        Status::InsufficientEvidence(
            "a benchmark summary's frame count, time and average disagree"
        )
    );
    // Another kind of file.
    let mut wrong: serde_json::Value = serde_json::from_str(&summary(60.0, 58.0)).unwrap();
    wrong["RootType"] = serde_json::json!("somethingElse");
    assert_eq!(
        check(&fx, &receipt_of(&fx, &wrong.to_string())),
        Status::InsufficientEvidence("raw evidence is not a world benchmark summary")
    );
    // Another vendor's GPU.
    let mut other: serde_json::Value = serde_json::from_str(&summary(60.0, 58.0)).unwrap();
    other["Data"]["gpuName"] = serde_json::json!("NVIDIA GeForce");
    assert_eq!(
        check(&fx, &receipt_of(&fx, &other.to_string())),
        Status::InsufficientEvidence("benchmark summaries name different or non-AMD GPUs")
    );
    // A benchmark longer than the window that supposedly contains it.
    let long = receipt_of(&fx, &summary(300.0, 58.0));
    assert_eq!(
        check(&fx, &long),
        Status::InsufficientEvidence(
            "a benchmark ran longer than the launch window that contains it"
        )
    );
}

#[test]
fn raw_evidence_that_changed_or_vanished_fails_the_receipt() {
    let fx = fixture();
    let sealed = receipt(&fx);
    std::fs::write(fx.evidence.join("run-4.json"), "{\"run\":999}").unwrap();
    assert_eq!(
        check(&fx, &sealed),
        Status::InsufficientEvidence("raw evidence changed")
    );
    let fx = fixture();
    let sealed = receipt(&fx);
    std::fs::remove_file(fx.evidence.join("run-0.json")).unwrap();
    assert_eq!(
        check(&fx, &sealed),
        Status::InsufficientEvidence("raw evidence missing")
    );
    // An evidence path that escapes the directory is refused.
    let fx = fixture();
    let mut escaping = receipt(&fx);
    escaping.runs[0].evidence_file = "../run-0.json".into();
    assert_eq!(
        check(&fx, &escaping.seal()),
        Status::InsufficientEvidence("raw evidence name is not a plain file name")
    );
    drop(fx.root);
}

#[test]
fn the_gate_reports_a_missing_receipt_and_refuses_an_oversized_one() {
    let fx = fixture();
    let gate = Gate {
        receipt_path: fx.root.path().join(RECEIPT_FILE),
        evidence_dir: fx.evidence.clone(),
        device: fx.device.clone(),
        software: Some(BTreeMap::new()),
    };
    assert_eq!(gate.status(NOW, None, &mut quiet), Status::Missing);
    std::fs::write(&gate.receipt_path, vec![b'x'; 600 * 1024]).unwrap();
    assert_eq!(gate.status(NOW, None, &mut quiet), Status::Unreadable);
}

#[path = "gpu_qualification_exposure_tests.rs"]
mod exposure;
