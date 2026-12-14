//! Host-only producers and reassessors; ignored by default, they read or write the real device's study root.
use std::path::PathBuf;

use super::{
    tests::{device, put},
    *,
};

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
                facts: None,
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
            max_attempt_seconds: 0,
            long_session: false,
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
    let mut wanted = receipt.envelope.clone();
    wanted.max_attempt_seconds = 90;
    assert_eq!(
        gate.status(now, Some(&wanted), &mut |_| Ok(0)),
        Status::Qualified
    );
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

/// Host-only, read-only reassessment of the receipt on disk under the current verifier. It writes
/// nothing and changes no GPU setting: it prints what the raw evidence establishes and what the verifier
/// now says. The journal count is supplied by the caller (`sudo -n journalctl -k`), because this process
/// cannot read the kernel journal.
/// `GPU_REASSESS_DIR=<study root> GPU_REASSESS_JOURNAL_EVENTS=<n> cargo test -p stutter --lib -- --ignored --nocapture reassess_existing_receipt`
#[test]
#[ignore = "host-only: read-only reassessment of the real receipt"]
fn reassess_existing_receipt() {
    let dir = PathBuf::from(std::env::var("GPU_REASSESS_DIR").unwrap());
    let events: u32 = std::env::var("GPU_REASSESS_JOURNAL_EVENTS")
        .unwrap()
        .parse()
        .unwrap();
    let gate = production_gate(&dir);
    let bytes = std::fs::read(&gate.receipt_path).unwrap();
    let receipt: Receipt = serde_json::from_slice(&bytes).unwrap();
    println!(
        "schema={} procedure={} runs={} thermal_bound={} claimed_sustained={}",
        receipt.schema,
        receipt.procedure,
        receipt.runs.len(),
        !receipt.config.thermal.is_empty(),
        receipt.sustained_seconds
    );
    match reconstruct(&receipt, &gate.evidence_dir) {
        Ok(facts) => println!(
            "reconstructed: launches={} measured_sustained_seconds={} longest_attempt_seconds={}",
            facts.launches, facts.sustained_seconds, facts.longest_attempt_seconds
        ),
        Err(why) => println!("reconstruction refused: {why}"),
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut replay = move |_from: u64| Ok(events);
    println!(
        "config-only status: {:?}",
        gate.status(now, None, &mut replay)
    );
    for seconds in [90_u32, 143, 600] {
        let mut wanted = receipt.envelope.clone();
        wanted.max_attempt_seconds = seconds;
        println!(
            "status for a {seconds} s attempt: {:?}",
            gate.status(now, Some(&wanted), &mut replay)
        );
    }
    // The same receipt with the thermal controls the device reports now, to show that thermal binding is
    // the only criterion the original evidence cannot meet. Never written anywhere.
    let mut hypothetical = receipt.clone();
    let now_identity = gate.current_identity();
    println!(
        "current identity readable: {:?}",
        now_identity.as_ref().err()
    );
    let Ok(now_identity) = now_identity else {
        return;
    };
    let (old, new) = (
        serde_json::to_value(&receipt.config).unwrap(),
        serde_json::to_value(&now_identity).unwrap(),
    );
    for key in old
        .as_object()
        .unwrap()
        .keys()
        .chain(new.as_object().unwrap().keys())
    {
        if old.get(key) != new.get(key) {
            println!(
                "differs from the receipt: {key}: receipt={:?} now={:?}",
                old.get(key).map(|v| v.to_string().len()),
                new.get(key).map(|v| v.to_string().len())
            );
        }
    }
    for key in ["graphics_driver", "vulkan_icd"] {
        println!(
            "software {key}: receipt_has={} equal={}",
            receipt.config.software.contains_key(key),
            receipt.config.software.get(key) == now_identity.software.get(key)
        );
    }
    hypothetical.config.thermal = now_identity.thermal;
    if let Ok(facts) = reconstruct(&receipt, &gate.evidence_dir) {
        hypothetical.sustained_seconds = facts.sustained_seconds;
    }
    let hypothetical = hypothetical.seal();
    let mut wanted = receipt.envelope.clone();
    wanted.max_attempt_seconds = 90;
    let bytes = serde_json::to_vec(&hypothetical).unwrap();
    println!(
        "hypothetical (thermal bound from the device now, NOT written): {:?}",
        verify(
            Some(&bytes),
            &gate.current_identity(),
            now,
            &gate.evidence_dir,
            Some(&wanted),
            &mut replay
        )
    );
}
