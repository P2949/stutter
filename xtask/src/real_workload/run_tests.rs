use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use super::{
    frames::{metrics, read_frametimes},
    health::fault_lines,
    manifest::*,
    outcome::Outcome,
    run::{Candidate, execution_argv, parse_candidate, run},
};
use crate::evidence_bundle::sha256::sha256_hex;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("stutter-rw-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn frame_logs_are_trimmed_by_warmup_and_damaged_data_is_refused() {
    let csv =
        "os,cpu\nlinux,x\nfps,frametime,elapsed\n60,10,1000000\n60,12,5000000\n60,14,9000000\n";
    // 5 ms of warmup drops the first frame by elapsed time.
    assert_eq!(read_frametimes(csv, 5.0).unwrap(), vec![12.0, 14.0]);
    assert_eq!(metrics(csv, 0.0).unwrap().frames, 3);
    assert!(
        read_frametimes("fps,frametime\n60,abc\n", 0.0).is_none(),
        "malformed row"
    );
    assert!(
        read_frametimes("fps,frametime\n60,-1\n", 0.0).is_none(),
        "non-positive frametime"
    );
    assert!(read_frametimes("a,b\n1,2\n", 0.0).is_none(), "no header");
    assert!(
        read_frametimes("fps,frametime\n", 0.0).is_none(),
        "no frames"
    );
    // Without an elapsed column the cumulative frametime stands in.
    assert_eq!(
        read_frametimes("frametime\n10\n10\n10\n", 15.0).unwrap(),
        vec![10.0, 10.0]
    );
}

#[test]
fn only_a_known_unprivileged_treatment_is_parsed_and_arms_differ_only_by_it() {
    assert_eq!(
        parse_candidate("taskset:2-3,6"),
        Some(Candidate::Taskset("2-3,6".into()))
    );
    assert_eq!(parse_candidate("gamemode"), Some(Candidate::GameMode));
    for not_gamemode in ["gamemode:1", "GameMode", "gamemoderun"] {
        assert_eq!(parse_candidate(not_gamemode), None, "{not_gamemode}");
    }
    for bad in ["taskset:", "taskset:1;rm", "nice:5", "cpu_affinity_profile"] {
        assert_eq!(parse_candidate(bad), None, "{bad}");
    }
    let manifest = tiny_manifest(
        "a".repeat(64),
        "taskset:0",
        vec!["game".into(), "--x".into()],
    );
    let candidate = Candidate::Taskset("0".into());
    let base = execution_argv(
        Path::new("/s"),
        Path::new("/c"),
        &manifest,
        Arm::Baseline,
        &candidate,
        Path::new("/w"),
    );
    let treat = execution_argv(
        Path::new("/s"),
        Path::new("/c"),
        &manifest,
        Arm::Treatment,
        &candidate,
        Path::new("/w"),
    );
    // Both arms start through the same witness; only the treatment has a prefix in front of it.
    for argv in [&base, &treat] {
        assert!(argv.ends_with(&["/w".to_owned(), "game".into(), "--x".into()]));
    }
    assert!(treat.windows(4).any(|w| w == ["taskset", "-c", "0", "sh"]));
    assert!(!base.contains(&"taskset".to_owned()));
    assert!(base.contains(&"--mangohud".to_owned()) && treat.contains(&"--mangohud".to_owned()));
}

#[test]
fn only_real_gpu_faults_in_the_kernel_log_count() {
    let log = "amdgpu 0000:03:00.0: amdgpu: ring gfx_0.0.0 timeout, signaled seq=1\nusb 1-1: new device\n[drm] GPU reset begin!\nsystem is during a string of events";
    assert_eq!(fault_lines(log).len(), 2);
    assert!(fault_lines("nothing wrong here").is_empty());
}

fn tiny_manifest(hash: String, candidate: &str, command: Vec<String>) -> Manifest {
    let metric = |name: &str| Metric {
        name: name.into(),
        unit: "ms".into(),
        direction: Direction::LowerIsBetter,
    };
    Manifest {
        schema_version: 1,
        evidence_kind: EvidenceKind::ControlledReal,
        source_commit: "a".repeat(40),
        binary_sha256: hash,
        workload: "fake".into(),
        launch_mode: LaunchMode::Native,
        work_unit: "50 frames".into(),
        command,
        time_boxed: false,
        instrumentation: vec!["mangohud".into()],
        context: Default::default(),
        warmup_seconds: 0,
        measure_seconds: 1,
        cooldown_seconds: 0,
        timeout_seconds: 30,
        max_pairs: 4,
        candidate: candidate.into(),
        primary: metric("frame_p99_ms"),
        min_effect_percent: 10.0,
        equivalence_margin_percent: 3.0,
        guardrails: vec![Guardrail {
            metric: metric("frame_mean_ms"),
            max_regression_percent: 5.0,
        }],
        abort_rules: vec![ABORT_ON_GPU_FAULT.into()],
    }
}

/// A stand-in for `stutter game-run` that makes a capture directory and runs the command.
fn fake_stutter(dir: &Path) -> PathBuf {
    let path = dir.join("fake-stutter");
    fs::write(
        &path,
        "#!/bin/sh\nroot=$3\nshift 5\nd=\"$root/$(date +%s%N)\"\nmkdir -p \"$d\"\nchmod 700 \"$d\"\nSTUTTER_CAPTURE_DIR=\"$d\" exec \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// A workload whose frametime really depends on the CPU affinity it was started with.
const WORKLOAD: &str = "cpus=$(awk '/Cpus_allowed_list/{print $2}' /proc/self/status); if [ \"$cpus\" = \"0\" ]; then ft=8; else ft=10; fi; { echo fps,frametime,elapsed; i=0; while [ $i -lt 50 ]; do i=$((i+1)); echo \"100,$ft,$((i*10000000))\"; done; } > \"$STUTTER_CAPTURE_DIR/log.csv\"";

fn manifest_file(dir: &Path, manifest: &Manifest) -> PathBuf {
    let path = dir.join("manifest.json");
    fs::write(&path, serde_json::to_string(manifest).unwrap()).unwrap();
    path
}

#[test]
fn the_engine_runs_counterbalanced_arms_and_the_treatment_really_changes_the_workload() {
    let dir = scratch("engine");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(
        hash,
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    let manifest_path = manifest_file(&dir, &manifest);
    let out = dir.join("out");
    let report = run(&manifest_path, &out, &stutter, false).unwrap();
    assert_eq!(report.executions, 8);
    assert_eq!(
        report.verdict.outcome,
        Outcome::PerformancePass,
        "{:?}",
        report.verdict
    );
    assert!((report.verdict.effect_percent - 20.0).abs() < 1e-6);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(
        mode(&out.join("captures/slot-000")),
        0o700,
        "game-run needs an owner-only capture root"
    );
    assert!(report.verdict.engineering_pass);
    // Resuming repeats nothing and gives the same verdict.
    let again = run(&manifest_path, &out, &stutter, false).unwrap();
    assert_eq!(again.verdict, report.verdict);
    // A changed manifest in the same output is a different study and is refused.
    let mut changed = manifest.clone();
    changed.min_effect_percent = 11.0;
    let changed_path = manifest_file(&dir.join("elsewhere-manifest").tap_create(), &changed);
    assert!(run(&changed_path, &out, &stutter, false).is_err());
    // The frozen binary hash must match the binary actually used.
    let mut wrong = manifest;
    wrong.binary_sha256 = "b".repeat(64);
    let wrong_path = manifest_file(&dir.join("wrong").tap_create(), &wrong);
    assert!(run(&wrong_path, &dir.join("out2"), &stutter, false).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unsupported_treatment_is_a_blocked_cohort_not_a_guess() {
    let dir = scratch("blocked");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(hash, "cpu_affinity_profile", vec!["true".into()]);
    let report = run(
        &manifest_file(&dir, &manifest),
        &dir.join("out"),
        &stutter,
        false,
    )
    .unwrap();
    assert_eq!(report.verdict.outcome, Outcome::BlockedResource);
    assert_eq!(report.executions, 0);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_workload_that_writes_no_log_is_inconclusive_with_a_damaged_engineering_path() {
    let dir = scratch("nolog");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(hash, "taskset:0", vec!["true".into()]);
    let report = run(
        &manifest_file(&dir, &manifest),
        &dir.join("out"),
        &stutter,
        false,
    )
    .unwrap();
    assert_eq!(report.verdict.outcome, Outcome::Inconclusive);
    assert!(!report.verdict.engineering_pass);
    fs::remove_dir_all(&dir).unwrap();
}

trait TapCreate {
    fn tap_create(self) -> PathBuf;
}

impl TapCreate for PathBuf {
    fn tap_create(self) -> PathBuf {
        fs::create_dir_all(&self).unwrap();
        self
    }
}

#[test]
fn arbitrary_frame_log_text_never_panics_and_damaged_logs_are_refused() {
    let tokens = [
        "fps",
        "frametime",
        "elapsed",
        ",",
        "\n",
        "60",
        "16.6",
        "-1",
        "NaN",
        "1e999",
        "abc",
        "",
        "\r",
        "é",
    ];
    let mut state = 0xABCD_EF01_2345_6789u64;
    for _ in 0..20_000 {
        let mut text = String::new();
        for _ in 0..(state % 20) {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            text.push_str(
                tokens[(state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % tokens.len()],
            );
        }
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        if let Some(times) = read_frametimes(&text, 0.0) {
            // Anything accepted is a non-empty list of finite positive times.
            assert!(
                !times.is_empty() && times.iter().all(|t| t.is_finite() && *t > 0.0),
                "{text:?}"
            );
        }
    }
}

#[test]
fn a_gamemode_comparison_is_the_whole_profile_on_against_off_and_nothing_else_differs() {
    let manifest = tiny_manifest(
        "a".repeat(64),
        "gamemode",
        vec!["game".into(), "--x".into()],
    );
    let base = execution_argv(
        Path::new("/s"),
        Path::new("/c"),
        &manifest,
        Arm::Baseline,
        &Candidate::GameMode,
        Path::new("/w"),
    );
    let treat = execution_argv(
        Path::new("/s"),
        Path::new("/c"),
        &manifest,
        Arm::Treatment,
        &Candidate::GameMode,
        Path::new("/w"),
    );
    assert!(
        !base.contains(&"gamemoderun".to_owned()),
        "the baseline has no GameMode at all"
    );
    assert!(treat.windows(3).any(|w| w == ["--", "gamemoderun", "sh"]));
    // Everything before the treatment prefix is identical in both arms.
    let tail = base.len() - 6;
    assert_eq!(base[..tail], treat[..tail]);
    assert_eq!(base[tail..], treat[tail + 1..]);
}

/// A run that crashed or was killed is not a measurement even when it left frames behind; a clean pair still counts
/// (XT-13).
#[test]
fn a_crashed_or_killed_run_with_frames_is_damaged_not_a_measurement() {
    use super::run::{Execution, assemble};
    let manifest = tiny_manifest("b".repeat(64), "gamemode", vec!["x".into()]);
    let execution = |pair: u32, arm: &str, exit: &str, primary: f64| Execution {
        slot: pair * 2,
        pair,
        arm: arm.into(),
        exit: exit.into(),
        frames: 50,
        metrics: [
            ("frame_p99_ms".to_owned(), primary),
            ("frame_mean_ms".to_owned(), 10.0),
        ]
        .into(),
        gpu_faults: Vec::new(),
        gpu_health_observed: true,
        allowed_cpus: None,
        gamemode_active: Some(arm == "treatment"),
    };
    let clean = |pair: u32| {
        [
            execution(pair, "baseline", "exited:0", 10.0),
            execution(pair, "treatment", "exited:0", 8.0),
        ]
    };
    for bad in ["exited:139", "exited:-1", "signalled", "timed_out"] {
        let mut runs: Vec<Execution> = (0..4).flat_map(clean).collect();
        runs[1] = execution(0, "treatment", bad, 8.0);
        let verdict = assemble(&manifest, &runs, true);
        assert!(!verdict.engineering_pass, "{bad}: {verdict:?}");
        assert_ne!(verdict.outcome, Outcome::PerformancePass, "{bad}");
    }
    let runs: Vec<Execution> = (0..4).flat_map(clean).collect();
    assert!(assemble(&manifest, &runs, true).engineering_pass);
    // GameMode not read as active under the treatment, or active under the baseline too, is no comparison.
    for (slot, arm_active) in [(1, None), (1, Some(false)), (0, Some(true))] {
        let mut runs: Vec<Execution> = (0..4).flat_map(clean).collect();
        runs[slot].gamemode_active = arm_active;
        assert!(
            !assemble(&manifest, &runs, true).engineering_pass,
            "{slot} {arm_active:?}"
        );
    }
    // A deadline end is a declared censoring, not a failure.
    let mut runs: Vec<Execution> = (0..4).flat_map(clean).collect();
    runs[1] = execution(0, "treatment", "ended_by_deadline", 8.0);
    assert!(assemble(&manifest, &runs, true).engineering_pass);
}

/// A corrupt frozen manifest or slot seal is refused and left alone, and a binary that changes between slots stops the
/// study before the next slot starts (XT-13).
#[test]
fn corrupt_seals_are_never_overwritten_or_rerun_and_a_changed_binary_stops_the_study() {
    use super::run::run_guarded;
    let dir = scratch("seals");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(
        hash,
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    let manifest_path = manifest_file(&dir, &manifest);

    // An unreadable-as-manifest frozen file is refused, not replaced.
    let out = dir.join("garbled");
    fs::create_dir_all(&out).unwrap();
    fs::write(out.join("manifest.json"), b"{ torn").unwrap();
    assert!(run(&manifest_path, &out, &stutter, false).is_err());
    assert_eq!(fs::read(out.join("manifest.json")).unwrap(), b"{ torn");
    assert!(!out.join("slot-000.json").exists(), "nothing was started");

    // A torn slot seal is an error; the slot is not run again and no later slot starts.
    let out = dir.join("torn");
    run(&manifest_path, &out, &stutter, false).unwrap();
    let seal = out.join("slot-003.json");
    fs::write(&seal, b"{ torn").unwrap();
    let later = out.join("slot-004.json");
    fs::remove_file(&later).unwrap();
    assert!(run(&manifest_path, &out, &stutter, false).is_err());
    assert_eq!(fs::read(&seal).unwrap(), b"{ torn");
    assert!(!later.exists(), "a later slot started after a corrupt one");

    // A binary changed between slots stops the study at that slot.
    let out = dir.join("swapped");
    let calls = std::cell::Cell::new(0);
    let result = run_guarded(&manifest_path, &out, &stutter, false, &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 3 {
            let mut bytes = fs::read(&stutter).unwrap();
            bytes.extend_from_slice(b"\n# changed\n");
            fs::write(&stutter, bytes).unwrap();
        }
        Ok(())
    });
    assert!(result.is_err());
    assert!(out.join("slot-001.json").exists());
    assert!(
        !out.join("slot-002.json").exists(),
        "a slot ran on a changed binary"
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// XT-12: with GPU health required, a kernel log that cannot be read starts nothing, and one that is unreadable only
/// after the first slot stops the study before the next.
#[test]
fn an_unreadable_kernel_log_starts_no_slot_and_stops_the_study_when_it_goes_dark() {
    use super::run::run_with_gpu_log;
    let dir = scratch("dark-log");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(
        hash,
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    let manifest_path = manifest_file(&dir, &manifest);

    let out = dir.join("never-readable");
    let result = run_with_gpu_log(
        &manifest_path,
        &out,
        &stutter,
        true,
        &|| Ok(()),
        &|_| None,
        &|_| {},
    );
    assert!(format!("{:#}", result.unwrap_err()).contains("GPU health is unknown"));
    assert!(!out.join("slot-000.json").exists(), "a slot started blind");

    let out = dir.join("goes-dark");
    let reads = std::cell::Cell::new(0);
    let result = run_with_gpu_log(
        &manifest_path,
        &out,
        &stutter,
        true,
        &|| Ok(()),
        &|_| {
            reads.set(reads.get() + 1);
            // Read 1 gates slot 0, read 2 is slot 0's own check, read 3 gates slot 1 and finds the log gone.
            (reads.get() < 3).then(Vec::new)
        },
        &|_| {},
    );
    assert!(result.is_err());
    assert!(out.join("slot-000.json").exists());
    assert!(
        !out.join("slot-001.json").exists(),
        "a slot ran with no log"
    );
    fs::remove_dir_all(&dir).unwrap();
}

/// The frozen cooldown is waited between measurements, never before the first and never skipped.
#[test]
fn the_frozen_cooldown_separates_every_pair_of_slots() {
    use super::run::run_with_gpu_log;
    let dir = scratch("cooldown");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let mut manifest = tiny_manifest(
        hash,
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    manifest.cooldown_seconds = 7;
    let manifest_path = manifest_file(&dir, &manifest);
    let waits = std::cell::RefCell::new(Vec::new());
    let out = dir.join("out");
    run_with_gpu_log(
        &manifest_path,
        &out,
        &stutter,
        false,
        &|| Ok(()),
        &|_| Some(Vec::new()),
        &|wait| waits.borrow_mut().push(wait),
    )
    .unwrap();
    // Eight slots (four pairs) have seven gaps, each the frozen length.
    assert_eq!(*waits.borrow(), vec![std::time::Duration::from_secs(7); 7]);
    fs::remove_dir_all(&dir).unwrap();
}

/// XT-13: a pinned treatment counts only when the workload really started on the CPUs asked for. A wrapper that drops
/// the pin, and a sealed slot that never recorded a mask, leave the pair damaged.
#[test]
fn a_treatment_that_did_not_get_its_cpus_is_not_a_measurement_of_it() {
    use super::run::{Execution, assemble};
    let dir = scratch("wrong-affinity");
    let stutter = dir.join("drops-the-pin");
    fs::write(
        &stutter,
        "#!/bin/sh\nroot=$3\nshift 5\nif [ \"$1\" = taskset ]; then shift 3; fi\nd=\"$root/$(date +%s%N)\"\nmkdir -p \"$d\"\nchmod 700 \"$d\"\nSTUTTER_CAPTURE_DIR=\"$d\" exec \"$@\"\n",
    )
    .unwrap();
    fs::set_permissions(&stutter, fs::Permissions::from_mode(0o755)).unwrap();
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(
        hash,
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    let manifest_path = manifest_file(&dir, &manifest);
    let out = dir.join("out");
    let report = run(&manifest_path, &out, &stutter, false).unwrap();
    // On a host with one CPU the mask is "0" either way and there is nothing to tell apart.
    let inherited = fs::read_to_string(out.join("slot-000.affinity")).unwrap();
    if inherited.split_whitespace().nth(1) != Some("0") {
        assert!(!report.verdict.engineering_pass, "{:?}", report.verdict);
        assert_ne!(report.verdict.outcome, Outcome::PerformancePass);
    }

    let mut runs: Vec<Execution> = (0..8)
        .map(|slot| {
            let text = fs::read_to_string(out.join(format!("slot-{slot:03}.json"))).unwrap();
            serde_json::from_str(&text).unwrap()
        })
        .collect();
    for run in &mut runs {
        run.allowed_cpus = Some("0".into());
    }
    assert!(assemble(&manifest, &runs, false).engineering_pass);
    for wrong in [None, Some("0-1".to_owned()), Some("1".to_owned())] {
        let mut runs = runs.clone();
        for run in runs.iter_mut().filter(|run| run.arm == "treatment") {
            run.allowed_cpus.clone_from(&wrong);
        }
        assert!(
            !assemble(&manifest, &runs, false).engineering_pass,
            "{wrong:?}"
        );
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// XT-13: only rules the engine acts on can be declared, and declaring that an unreadable kernel log blocks the cohort
/// makes it do so without any flag.
#[test]
fn a_declared_abort_rule_is_one_the_engine_enforces() {
    use super::run::run_with_gpu_log;
    let mut manifest = tiny_manifest("a".repeat(64), "gamemode", vec!["game".into()]);
    for rules in [
        vec![],
        vec![ABORT_ON_UNREADABLE_LOG.to_owned()],
        vec![
            ABORT_ON_GPU_FAULT.to_owned(),
            "stop if the fans are loud".to_owned(),
        ],
    ] {
        manifest.abort_rules = rules;
        assert!(manifest.validate().is_err(), "{:?}", manifest.abort_rules);
    }
    let dir = scratch("declared-rule");
    let stutter = fake_stutter(&dir);
    let mut manifest = tiny_manifest(
        sha256_hex(&fs::read(&stutter).unwrap()),
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    manifest.abort_rules.push(ABORT_ON_UNREADABLE_LOG.into());
    let manifest_path = manifest_file(&dir, &manifest);
    let out = dir.join("out");
    let result = run_with_gpu_log(
        &manifest_path,
        &out,
        &stutter,
        false,
        &|| Ok(()),
        &|_| None,
        &|_| {},
    );
    assert!(result.is_err());
    assert!(!out.join("slot-000.json").exists());
    fs::remove_dir_all(&dir).unwrap();
}

/// The abort rule outlives the process: a rerun after a recorded GPU fault starts no further slot.
#[test]
fn a_rerun_after_a_recorded_gpu_fault_starts_nothing() {
    use super::run::run_with_gpu_log;
    let dir = scratch("fault-rerun");
    let stutter = fake_stutter(&dir);
    let manifest = tiny_manifest(
        sha256_hex(&fs::read(&stutter).unwrap()),
        "taskset:0",
        vec!["sh".into(), "-c".into(), WORKLOAD.into()],
    );
    let manifest_path = manifest_file(&dir, &manifest);
    let out = dir.join("out");
    let reset = |_| Some(vec!["amdgpu: GPU reset".to_owned()]);
    let clean = |_| Some(Vec::new());
    for log in [&reset as &dyn Fn(u64) -> Option<Vec<String>>, &clean] {
        run_with_gpu_log(
            &manifest_path,
            &out,
            &stutter,
            false,
            &|| Ok(()),
            log,
            &|_| {},
        )
        .unwrap();
        assert!(out.join("slot-000.json").is_file());
        assert!(!out.join("slot-001.json").exists());
    }
    fs::remove_dir_all(&dir).unwrap();
}

/// XT-16: a game that starts while a slot runs ends it. The slot stays marked as started and is never run again.
#[test]
fn a_game_that_starts_mid_slot_stops_it_and_the_slot_is_not_run_again() {
    use super::run::run_guarded;
    let dir = scratch("mid-slot");
    let stutter = fake_stutter(&dir);
    let hash = sha256_hex(&fs::read(&stutter).unwrap());
    let manifest = tiny_manifest(hash, "taskset:0", vec!["sleep".into(), "60".into()]);
    let manifest_path = manifest_file(&dir, &manifest);
    let out = dir.join("out");
    let looks = std::cell::Cell::new(0);
    let started = std::time::Instant::now();
    let why = run_guarded(&manifest_path, &out, &stutter, false, &|| {
        looks.set(looks.get() + 1);
        anyhow::ensure!(looks.get() < 3, "a game started");
        Ok(())
    })
    .unwrap_err()
    .to_string();
    assert!(
        why.contains("stopped while slot 0 was running") && why.contains("a game started"),
        "{why}"
    );
    assert!(started.elapsed() < std::time::Duration::from_secs(30));
    assert!(out.join("slot-000.started").exists());
    assert!(!out.join("slot-000.json").exists());
    let again = run(&manifest_path, &out, &stutter, false)
        .unwrap_err()
        .to_string();
    assert!(again.contains("cannot be resumed"), "{again}");
    fs::remove_dir_all(&dir).unwrap();
}
