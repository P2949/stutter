use super::*;

const NOW: u64 = 1_800_000_000;

fn put(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A fake sysfs `device` directory with the stable fields of a tuned card.
fn device(root: &Path, voltage: &str) -> PathBuf {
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
    device
}

fn set_voltage(device: &Path, voltage: &str) {
    put(
        &device.join("pp_od_clk_voltage"),
        &format!(
            "OD_SCLK_OFFSET:\n0Mhz\nOD_MCLK:\n0: 97Mhz\nOD_VDDGFX_OFFSET:\n{voltage}\nOD_RANGE:\n"
        ),
    );
}

fn identity(device: &Path) -> ConfigIdentity {
    capture_identity(device, "6.18.57", BTreeMap::new()).unwrap()
}

fn envelope() -> Envelope {
    Envelope {
        game_app_id: 1_091_500,
        game_build: "27201887".into(),
        proton_sources: vec!["ge".into(), "cachy_os".into()],
    }
}

struct Fixture {
    root: tempfile::TempDir,
    device: PathBuf,
    evidence: PathBuf,
}

fn fixture() -> Fixture {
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

fn receipt(fx: &Fixture) -> Receipt {
    let runs = (0..MIN_CLEAN_RUNS)
        .map(|n| {
            let name = format!("run-{n}.json");
            let body = format!("{{\"run\":{n}}}");
            std::fs::write(fx.evidence.join(&name), &body).unwrap();
            RunRecord {
                id: format!("r{n}"),
                stratum: if n % 2 == 0 { "cpu" } else { "gpu" }.into(),
                boot_id: "boot-a".into(),
                started_unix: NOW - 5000 + (n as u64) * 100,
                ended_unix: NOW - 5000 + (n as u64) * 100 + 90,
                clean: true,
                evidence_file: name,
                evidence_sha256: stutter_core::hash::sha256_hex(body.as_bytes()),
            }
        })
        .collect();
    Receipt {
        schema: SCHEMA_VERSION,
        procedure: PROCEDURE_VERSION,
        created_unix: NOW - 60,
        config: identity(&fx.device),
        config_fingerprint: String::new(),
        envelope: envelope(),
        runs,
        sustained_seconds: MIN_SUSTAINED_SECONDS,
        journal: JournalCoverage {
            from_unix: NOW - 6000,
            to_unix: NOW - 10,
            readable: true,
            fatal_events: 0,
        },
        restore_proven: true,
        claimed_outcome: "passed".into(),
        record_sha256: String::new(),
    }
    .seal()
}

fn check(fx: &Fixture, receipt: &Receipt) -> Status {
    let bytes = serde_json::to_vec(receipt).unwrap();
    verify(
        Some(&bytes),
        &Ok(identity(&fx.device)),
        NOW,
        &fx.evidence,
        Some(&envelope()),
    )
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
    assert!(capture_identity(&fx.device, "6.18.57", BTreeMap::new()).is_err());
    let fx = fixture();
    put(
        &fx.device.join("pp_od_clk_voltage"),
        "OD_SCLK_OFFSET:\n0Mhz\n",
    );
    assert_eq!(
        capture_identity(&fx.device, "6.18.57", BTreeMap::new()),
        Err(IdentityError::Malformed("OD_VDDGFX_OFFSET"))
    );
    assert!(capture_identity(&fx.device, "", BTreeMap::new()).is_err());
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
        verify(Some(&bytes), &new_kernel, NOW, &fx.evidence, None),
        Status::ConfigDrift
    );
    let mut software = BTreeMap::new();
    software.insert("graphics".to_owned(), "mesa-26.3.0".to_owned());
    let new_driver = capture_identity(&fx.device, "6.18.57", software);
    assert_eq!(
        verify(Some(&bytes), &new_driver, NOW, &fx.evidence, None),
        Status::ConfigDrift
    );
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
        verify(Some(&bytes), &broken, NOW, &fx.evidence, None),
        Status::CurrentConfigUnreadable(_)
    ));
}

#[test]
fn missing_garbage_old_schema_and_failed_receipts_are_refused() {
    let fx = fixture();
    let ok = Ok(identity(&fx.device));
    assert_eq!(verify(None, &ok, NOW, &fx.evidence, None), Status::Missing);
    assert_eq!(
        verify(Some(b"not json"), &ok, NOW, &fx.evidence, None),
        Status::Unreadable
    );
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
    let bytes = serde_json::to_vec(&receipt(&fx)).unwrap();
    let ok = Ok(identity(&fx.device));
    let mut updated = envelope();
    updated.game_build = "28000000".into();
    assert_eq!(
        verify(Some(&bytes), &ok, NOW, &fx.evidence, Some(&updated)),
        Status::OutsideEnvelope
    );
    let mut other_tool = envelope();
    other_tool.proton_sources = vec!["em".into()];
    assert_eq!(
        verify(Some(&bytes), &ok, NOW, &fx.evidence, Some(&other_tool)),
        Status::OutsideEnvelope
    );
    // A subset of the tested tools is covered.
    let mut subset = envelope();
    subset.proton_sources = vec!["ge".into()];
    assert_eq!(
        verify(Some(&bytes), &ok, NOW, &fx.evidence, Some(&subset)),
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
            "a launch is unclean or outside the journal coverage",
            Box::new(|r| r.runs[3].clean = false),
        ),
        (
            "a launch is unclean or outside the journal coverage",
            Box::new(|r| r.runs[0].started_unix = 1),
        ),
        (
            "a launch has no workload stratum",
            Box::new(|r| r.runs[0].stratum = String::new()),
        ),
        (
            "sustained exposure too short",
            Box::new(|r| r.sustained_seconds = 10),
        ),
        (
            "journal unreadable or a fatal event recorded",
            Box::new(|r| r.journal.fatal_events = 1),
        ),
        (
            "journal unreadable or a fatal event recorded",
            Box::new(|r| r.journal.readable = false),
        ),
        (
            "restoration not proven",
            Box::new(|r| r.restore_proven = false),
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
fn raw_evidence_that_changed_or_vanished_fails_the_receipt() {
    let fx = fixture();
    let sealed = receipt(&fx);
    std::fs::write(fx.evidence.join("run-4.json"), "{\"run\":999}").unwrap();
    assert_eq!(
        check(&fx, &sealed),
        Status::InsufficientEvidence("raw evidence missing or changed")
    );
    let fx = fixture();
    let sealed = receipt(&fx);
    std::fs::remove_file(fx.evidence.join("run-0.json")).unwrap();
    assert_eq!(
        check(&fx, &sealed),
        Status::InsufficientEvidence("raw evidence missing or changed")
    );
    // An evidence path that escapes the directory is refused.
    let fx = fixture();
    let mut escaping = receipt(&fx);
    escaping.runs[0].evidence_file = "../run-0.json".into();
    assert_eq!(
        check(&fx, &escaping.seal()),
        Status::InsufficientEvidence("raw evidence missing or changed")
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
        software: BTreeMap::new(),
    };
    assert_eq!(gate.status(NOW, None), Status::Missing);
    std::fs::write(&gate.receipt_path, vec![b'x'; 600 * 1024]).unwrap();
    assert_eq!(gate.status(NOW, None), Status::Unreadable);
}

/// Host-only producer for the owner-requested receipt. It reads a dossier input (run list, raw
/// evidence paths, journal window, envelope), copies each raw evidence file next to the receipt,
/// hashes it itself, reads the CURRENT device identity through the production gate, seals and writes
/// the receipt, then proves it with the same verifier the guard uses. It cannot qualify anything the
/// verifier would refuse.
/// `GPU_MINT_INPUT=<input.json> GPU_MINT_OUT=<dir> cargo test -p stutter --lib -- --ignored mint_receipt_from_dossier`
#[test]
#[ignore = "host-only: mints the owner-requested receipt on the real device"]
fn mint_receipt_from_dossier() {
    let input: serde_json::Value =
        serde_json::from_slice(&std::fs::read(std::env::var("GPU_MINT_INPUT").unwrap()).unwrap())
            .unwrap();
    let out = PathBuf::from(std::env::var("GPU_MINT_OUT").unwrap());
    let gate = production_gate(&out);
    std::fs::create_dir_all(&gate.evidence_dir).unwrap();
    let config = gate.current_identity().expect("device identity readable");
    let runs: Vec<RunRecord> = input["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| {
            let bytes = std::fs::read(run["evidence_src"].as_str().unwrap()).unwrap();
            let name = run["evidence_file"].as_str().unwrap().to_owned();
            std::fs::write(gate.evidence_dir.join(&name), &bytes).unwrap();
            RunRecord {
                id: run["id"].as_str().unwrap().to_owned(),
                stratum: run["stratum"].as_str().unwrap().to_owned(),
                boot_id: run["boot_id"].as_str().unwrap().to_owned(),
                started_unix: run["started_unix"].as_u64().unwrap(),
                ended_unix: run["ended_unix"].as_u64().unwrap(),
                clean: true,
                evidence_file: name,
                evidence_sha256: stutter_core::hash::sha256_hex(&bytes),
            }
        })
        .collect();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let envelope = &input["envelope"];
    let receipt = Receipt {
        schema: SCHEMA_VERSION,
        procedure: PROCEDURE_VERSION,
        created_unix: now,
        config,
        config_fingerprint: String::new(),
        envelope: Envelope {
            game_app_id: envelope["game_app_id"].as_u64().unwrap() as u32,
            game_build: envelope["game_build"].as_str().unwrap().to_owned(),
            proton_sources: envelope["proton_sources"]
                .as_array()
                .unwrap()
                .iter()
                .map(|source| source.as_str().unwrap().to_owned())
                .collect(),
        },
        runs,
        sustained_seconds: input["sustained_seconds"].as_u64().unwrap(),
        journal: JournalCoverage {
            from_unix: input["journal_from_unix"].as_u64().unwrap(),
            to_unix: now,
            readable: true,
            fatal_events: input["fatal_events"].as_u64().unwrap() as u32,
        },
        restore_proven: true,
        claimed_outcome: "passed".to_owned(),
        record_sha256: String::new(),
    }
    .seal();
    std::fs::write(
        &gate.receipt_path,
        serde_json::to_vec_pretty(&receipt).unwrap(),
    )
    .unwrap();
    assert_eq!(gate.status(now, Some(&receipt.envelope)), Status::Qualified);
}

#[test]
fn the_sole_amd_device_is_found_among_the_other_entries_of_a_real_drm_directory() {
    let root = tempfile::tempdir().unwrap();
    let real = device(&root.path().join("pci"), "0mV");
    let drm = root.path().join("drm");
    // What /sys/class/drm really holds: non-card entries and connector directories next to the card.
    put(&drm.join("version"), "drm 1.1\n");
    std::fs::create_dir_all(drm.join("renderD128")).unwrap();
    std::fs::create_dir_all(drm.join("card1-DP-1")).unwrap();
    std::fs::create_dir_all(drm.join("card1")).unwrap();
    std::os::unix::fs::symlink(&real, drm.join("card1/device")).unwrap();
    assert_eq!(
        sole_amd_device(&drm).as_deref(),
        Some(drm.join("card1/device").as_path())
    );
    // A second AMD card makes it ambiguous, never guessed.
    std::fs::create_dir_all(drm.join("card2")).unwrap();
    std::os::unix::fs::symlink(&real, drm.join("card2/device")).unwrap();
    assert_eq!(sole_amd_device(&drm), None);
}

#[test]
fn a_nul_padded_overdrive_table_like_the_real_sysfs_file_is_read() {
    let root = tempfile::tempdir().unwrap();
    let device = device(root.path(), "0mV");
    // The kernel pads the table with NUL bytes between its sections.
    put(
        &device.join("pp_od_clk_voltage"),
        "OD_SCLK_OFFSET:\n0Mhz\nOD_MCLK:\n0: 97Mhz\n1: 1259MHz\n\0\0\0\0\0\0OD_VDDGFX_OFFSET:\n-60mV\n\0\0\0\0OD_RANGE:\nSCLK_OFFSET: -500Mhz 1000Mhz\n",
    );
    let identity = capture_identity(&device, "6.18.57", BTreeMap::new()).unwrap();
    assert_eq!(
        (identity.voltage_offset_mv, identity.sclk_offset_mhz),
        (-60, 0)
    );
}
