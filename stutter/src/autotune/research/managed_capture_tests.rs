//! Audit 37 section 3: managed capture as a declared, authenticated research factor.
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

use super::*;

const CONTRACT: InstrumentationContractV1 = InstrumentationContractV1 {
    version: 1,
    producer: CaptureProducer::MangoHudFrameLog,
};

const LOG: &str = "\
os,cpu,gpu,ram,kernel,driver,cpuscheduler\n\
'Linux',cpu,gpu,1,6.18,,performance\n\
fps,frametime,cpu_load,cpu_power,gpu_load,cpu_temp,gpu_temp,gpu_core_clock,gpu_mem_clock,gpu_vram_used,gpu_power,ram_used,swap_used,process_rss,cpu_mhz,elapsed\n\
59.9,16.69,3,0,0,44,0,950,0,0,0,10,2,0,800,39991331\n\
60.1,16.64,3,0,0,44,0,950,0,0,0,10,2,0,800,56631331\n";

fn study() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let compat = dir.path().join("study/compatdata");
    std::fs::create_dir_all(&compat).unwrap();
    (dir, compat)
}

fn write_log(dir: &Path, name: &str, text: &str, mode: u32) {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(dir.join(name))
        .unwrap();
    std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
    std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(mode)).unwrap();
}

fn uid() -> u32 {
    crate::syscall::geteuid()
}

/// This test process stands in for the game: it holds the log open for writing and is seen doing so.
fn observed(capture: &mut AttemptCaptureV1, name: &str) -> std::fs::File {
    let file = std::fs::OpenOptions::new()
        .append(true)
        .open(capture.dir.join(name))
        .unwrap();
    let (proc_root, pid) = (Path::new("/proc"), std::process::id());
    let ticks = crate::telemetry::proc_view::live_process(proc_root, pid)
        .unwrap()
        .start_ticks;
    observe_writer(capture, proc_root, pid, ticks);
    file
}

#[test]
fn only_version_one_of_a_known_producer_is_a_contract() {
    assert!(CONTRACT.validate().is_ok());
    assert!(
        InstrumentationContractV1 {
            version: 2,
            ..CONTRACT
        }
        .validate()
        .is_err()
    );
    let parsed: InstrumentationContractV1 =
        serde_json::from_str(r#"{"version":1,"producer":"mango_hud_frame_log"}"#).unwrap();
    assert_eq!(parsed, CONTRACT);
    assert!(
        serde_json::from_str::<InstrumentationContractV1>(
            r#"{"version":1,"producer":"mango_hud_frame_log","path":"/tmp"}"#
        )
        .is_err()
    );
}

#[test]
fn each_attempt_gets_its_own_study_owned_directory_and_only_the_contracts_environment() {
    let (_dir, compat) = study();
    let (first, env) = prepare(&CONTRACT, &compat, uid()).unwrap();
    let (second, _) = prepare(&CONTRACT, &compat, uid()).unwrap();
    let root = compat.parent().unwrap().join(CAPTURE_ROOT_NAME);
    assert_eq!(first.dir.parent(), Some(root.as_path()));
    assert_ne!(first.dir, second.dir);
    assert_eq!(
        std::fs::metadata(&first.dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(env.len(), 2);
    assert_eq!(env["MANGOHUD"], "1");
    assert_eq!(
        env["MANGOHUD_CONFIG"],
        format!(
            "output_folder={},autostart_log=1,log_interval=0",
            first.dir.display()
        )
    );
    // The composed keys are the campaign's own: the dispatcher refuses them only when they come from elsewhere.
    assert!(
        env.keys()
            .all(|key| super::super::dispatcher::controlled(key))
    );
}

#[test]
fn the_producer_is_authenticated_to_the_attempts_own_process_and_whole_population() {
    let (_dir, compat) = study();
    let (mut capture, _) = prepare(&CONTRACT, &compat, uid()).unwrap();
    bind_process(&capture, uid(), "boot", 500, 9).unwrap();
    // Bound once: a second binding is refused.
    assert!(bind_process(&capture, uid(), "boot", 501, 9).is_err());
    let started = 0;
    // No log yet.
    assert!(authenticate(&capture, uid(), "boot", (500, 9), started).is_err());
    write_log(
        &capture.dir,
        "Cyberpunk2077_2026-12-08_14-00-00.csv",
        LOG,
        0o600,
    );
    write_log(
        &capture.dir,
        "Cyberpunk2077_2026-12-08_14-00-00_summary.csv",
        "summary\n",
        0o600,
    );
    // A log nobody was seen writing, such as one a helper left in the directory, is not the game's.
    assert!(authenticate(&capture, uid(), "boot", (500, 9), started).is_err());
    let _writing = observed(&mut capture, "Cyberpunk2077_2026-12-08_14-00-00.csv");
    let record = authenticate(&capture, uid(), "boot", (500, 9), started).unwrap();
    assert_eq!(record.frames, 2);
    assert_eq!(
        record.frame_log_sha256,
        stutter_core::hash::sha256_hex(LOG.as_bytes())
    );
    assert_eq!((record.pid, record.start_ticks), (500, 9));
    // Another process, another start time or another boot is not the producer.
    assert!(authenticate(&capture, uid(), "boot", (501, 9), started).is_err());
    assert!(authenticate(&capture, uid(), "boot", (500, 10), started).is_err());
    assert!(authenticate(&capture, uid(), "other", (500, 9), started).is_err());
    // Nor is another user, nor a launch record that names another attempt's capture.
    assert!(authenticate(&capture, uid() + 1, "boot", (500, 9), started).is_err());
    let own = std::mem::replace(&mut capture.capture_id, "another-attempt".into());
    let refused = authenticate(&capture, uid(), "boot", (500, 9), started).unwrap_err();
    assert!(
        refused.to_string().contains("bound to another"),
        "{refused}"
    );
    capture.capture_id = own;
    // A log last written before the attempt started is not its log.
    assert!(authenticate(&capture, uid(), "boot", (500, 9), i64::MAX).is_err());
}

#[test]
fn an_ambiguous_shared_or_incomplete_log_is_refused() {
    let (_dir, compat) = study();
    let mut ambiguous = prepare(&CONTRACT, &compat, uid()).unwrap().0;
    bind_process(&ambiguous, uid(), "boot", 500, 9).unwrap();
    write_log(&ambiguous.dir, "a.csv", LOG, 0o600);
    write_log(&ambiguous.dir, "b.csv", LOG, 0o600);
    let _a = observed(&mut ambiguous, "a.csv");
    assert!(authenticate(&ambiguous, uid(), "boot", (500, 9), 0).is_err());

    let mut shared = prepare(&CONTRACT, &compat, uid()).unwrap().0;
    bind_process(&shared, uid(), "boot", 500, 9).unwrap();
    write_log(&shared.dir, "a.csv", LOG, 0o666);
    let _b = observed(&mut shared, "a.csv");
    assert!(authenticate(&shared, uid(), "boot", (500, 9), 0).is_err());

    let mut incomplete = prepare(&CONTRACT, &compat, uid()).unwrap().0;
    bind_process(&incomplete, uid(), "boot", 500, 9).unwrap();
    write_log(
        &incomplete.dir,
        "a.csv",
        &format!("{LOG}not,a,frame\n"),
        0o600,
    );
    let _c = observed(&mut incomplete, "a.csv");
    assert!(authenticate(&incomplete, uid(), "boot", (500, 9), 0).is_err());

    let mut headerless = prepare(&CONTRACT, &compat, uid()).unwrap().0;
    bind_process(&headerless, uid(), "boot", 500, 9).unwrap();
    write_log(&headerless.dir, "a.csv", "1,2,3\n", 0o600);
    let _d = observed(&mut headerless, "a.csv");
    assert!(authenticate(&headerless, uid(), "boot", (500, 9), 0).is_err());
}

/// The log is the file the game was seen writing, reached by its own name and by no other: one swapped in afterwards, a
/// second link to it and a symlink standing in for it are all refused.
#[test]
fn a_swapped_hard_linked_or_symlinked_log_is_not_the_games() {
    let (_dir, compat) = study();
    let ready = |name: &str| {
        let mut capture = prepare(&CONTRACT, &compat, uid()).unwrap().0;
        bind_process(&capture, uid(), "boot", 500, 9).unwrap();
        write_log(&capture.dir, name, LOG, 0o600);
        let writing = observed(&mut capture, name);
        (capture, writing)
    };
    let check = |capture: &AttemptCaptureV1| authenticate(capture, uid(), "boot", (500, 9), 0);

    let (swapped, _held) = ready("a.csv");
    check(&swapped).unwrap();
    // The same name now holds other bytes in another file.
    write_log(&swapped.dir, "a.tmp", LOG, 0o600);
    std::fs::rename(swapped.dir.join("a.tmp"), swapped.dir.join("a.csv")).unwrap();
    assert!(check(&swapped).is_err());

    let (linked, _held) = ready("a.csv");
    std::fs::hard_link(linked.dir.join("a.csv"), linked.dir.join("kept.bin")).unwrap();
    assert!(check(&linked).is_err());

    let (pointed, _held) = ready("a.csv");
    std::fs::rename(pointed.dir.join("a.csv"), pointed.dir.join("elsewhere.bin")).unwrap();
    std::os::unix::fs::symlink(pointed.dir.join("elsewhere.bin"), pointed.dir.join("a.csv"))
        .unwrap();
    assert!(check(&pointed).is_err());
}

/// Audit 37 section 3: a declared capture settles into the completion only when its layer ran, it was bound to the game
/// and its producer authenticates; without a declaration nothing changes.
#[test]
fn a_declared_capture_settles_only_with_a_bound_running_authenticated_producer() {
    use crate::autotune::research::loaded_runtime::RuntimeWitness;
    let (_dir, compat) = study();
    let boot = crate::telemetry::identity::read_boot_id().unwrap();
    let completion = || {
        let mut completion: super::super::cyberpunk::CyberpunkBenchmarkCompletion =
            serde_json::from_value(serde_json::json!({
                "schema_version": 1,
                "app_id": 1_091_500,
                "build_id": 7,
                "settings_sha256": "c".repeat(64),
                "scene": "builtin_benchmark",
                "proton_source": serde_json::to_value(crate::autotune::research::ProtonSource::Ge).unwrap(),
                "proton_identity_sha256": "d".repeat(64),
                "process": {
                    "pid": 500, "start_ticks": 9, "uid": uid(), "app_id": 1_091_500, "build_id": 7,
                    "executable_sha256": "a".repeat(64)
                },
                "started_unix_nanos": 0,
                "completed_unix_nanos": 1,
                "result_directory": "r",
                "metrics": {"average_fps": 60.0, "minimum_fps": null, "maximum_fps": null},
                "files": []
            }))
            .unwrap();
        let mut runtime = RuntimeWitness::fixture_matched().runtime;
        runtime.observe_late_instrumentation([
            crate::autotune::research::instrumentation_layers::InstrumentationLayer::MangoHud,
        ]);
        completion.loaded_runtime = Some(runtime);
        completion
    };
    // Undeclared: nothing to settle.
    let mut plain = completion();
    assert_eq!(settle(None, false, &mut plain), Ok(()));
    assert!(plain.managed_capture.is_none());
    // Declared, but never bound to the game, or its layer never ran.
    let (mut capture, _) = prepare(&CONTRACT, &compat, uid()).unwrap();
    assert_eq!(
        settle(Some(capture.clone()), false, &mut completion()),
        Err("ManagedCaptureProducerAbsent")
    );
    let mut unloaded = completion();
    unloaded.loaded_runtime = Some(RuntimeWitness::fixture_matched().runtime);
    assert_eq!(
        settle(Some(capture.clone()), true, &mut unloaded),
        Err("ManagedCaptureProducerAbsent")
    );
    // Bound and running, but no log: unauthenticated. With its log: settled into the completion.
    bind_process(&capture, uid(), &boot, 500, 9).unwrap();
    assert_eq!(
        settle(Some(capture.clone()), true, &mut completion()),
        Err("ManagedCaptureUnauthenticated")
    );
    write_log(&capture.dir, "Cyberpunk2077.csv", LOG, 0o600);
    let _writing = observed(&mut capture, "Cyberpunk2077.csv");
    // A valid log beside a second overlay is not this capture's measurement (PLAN T-04).
    let mut foreign = completion();
    if let Some(runtime) = foreign.loaded_runtime.as_mut() {
        runtime.observe_late_instrumentation([
            crate::autotune::research::instrumentation_layers::InstrumentationLayer::VkBasalt,
        ]);
    }
    assert_eq!(
        settle(Some(capture.clone()), true, &mut foreign),
        Err("ManagedCaptureForeignLayer")
    );
    assert!(foreign.managed_capture.is_none());
    // So is each other recognised layer on its own, an unknown Vulkan layer included.
    use crate::autotune::research::instrumentation_layers::InstrumentationLayer as Layer;
    for layer in [
        Layer::GameMode,
        Layer::ReShade,
        Layer::ObsCapture,
        Layer::UnknownVulkanLayer,
    ] {
        let mut beside = completion();
        if let Some(runtime) = beside.loaded_runtime.as_mut() {
            runtime.observe_late_instrumentation([layer]);
        }
        assert_eq!(
            settle(Some(capture.clone()), true, &mut beside),
            Err("ManagedCaptureForeignLayer"),
            "{layer:?}"
        );
        assert!(beside.managed_capture.is_none(), "{layer:?}");
    }
    let mut settled = completion();
    assert_eq!(settle(Some(capture), true, &mut settled), Ok(()));
    let record = settled.managed_capture.expect("settled");
    assert_eq!(record.frames, 2);
    // The campaign keeps the exact log, and verification replays that copy (PLAN A39-07).
    let archive = tempfile::tempdir().unwrap();
    std::fs::set_permissions(archive.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study_dir = std::fs::File::open(archive.path()).unwrap();
    use crate::autotune::research::raw_archive::{archive_capture, capture_matches};
    assert!(!capture_matches(&study_dir, uid(), &record));
    let mut room = crate::autotune::research::raw_archive::Room {
        used: 0,
        limit: u64::MAX,
    };
    archive_capture(&study_dir, &record, &mut 0, &mut room).unwrap();
    assert!(capture_matches(&study_dir, uid(), &record));
    resident_frames_are_compared(archive.path(), &study_dir, &record);
    let mut recounted = record.clone();
    recounted.frames = 3;
    assert!(!capture_matches(&study_dir, uid(), &recounted));
    let kept = archive
        .path()
        .join("raw/capture")
        .join(&record.capture_id)
        .join(&record.frame_log);
    std::fs::write(&kept, LOG.replace("59.9", "99.9")).unwrap();
    assert!(
        !capture_matches(&study_dir, uid(), &record),
        "same size, other content"
    );
}

/// Every sealed capture names its own attempt's process, the declared contract and a capture no other attempt used.
#[test]
fn a_sealed_capture_record_must_match_its_own_attempt_and_the_declared_contract() {
    use crate::autotune::research::cyberpunk::{
        CyberpunkBenchmarkCompletion, CyberpunkProcessIdentity, CyberpunkScenario,
        NativeBenchmarkMetrics,
    };
    let native = |pid: u32, start_ticks: u64, capture: Option<ManagedCaptureRecordV1>| {
        CyberpunkBenchmarkCompletion {
            schema_version: 1,
            app_id: 1_091_500,
            build_id: 1,
            scene: CyberpunkScenario::BuiltinBenchmark,
            settings_sha256: "c".repeat(64),
            proton_source: crate::autotune::research::ProtonSource::Ge,
            proton_identity_sha256: "e".repeat(64),
            process: CyberpunkProcessIdentity {
                pid: stutter_core::ids::Pid::new(pid),
                start_ticks,
                uid: 1000,
                app_id: 1_091_500,
                build_id: 1,
                executable_sha256: "a".repeat(64),
            },
            started_unix_nanos: 1,
            completed_unix_nanos: 2,
            result_directory: "result".into(),
            metrics: NativeBenchmarkMetrics {
                average_fps: 60.0,
                minimum_fps: None,
                maximum_fps: None,
            },
            context: None,
            loaded_runtime: None,
            runtime_binding: None,
            managed_capture: capture,
            display_sha256: None,
            files: Vec::new(),
        }
    };
    let record = |id: &str, pid: u32, start_ticks: u64, frames: u64| ManagedCaptureRecordV1 {
        contract: CONTRACT,
        capture_id: id.to_owned(),
        frame_log: "a.csv".into(),
        frame_log_sha256: "0".repeat(64),
        frames,
        pid,
        start_ticks,
        capture_dir: PathBuf::from("/unused"),
    };
    let check = |natives: Vec<CyberpunkBenchmarkCompletion>, contract| {
        records_consistent(natives.iter(), contract)
    };
    let good = vec![
        native(1, 10, Some(record("one", 1, 10, 5))),
        native(2, 20, Some(record("two", 2, 20, 5))),
    ];
    assert!(check(good, Some(CONTRACT)));
    // Another process, another start time, no frames, or a capture two attempts share.
    for bad in [
        vec![native(1, 10, Some(record("one", 9, 10, 5)))],
        vec![native(1, 10, Some(record("one", 1, 11, 5)))],
        vec![native(1, 10, Some(record("one", 1, 10, 0)))],
        vec![
            native(1, 10, Some(record("one", 1, 10, 5))),
            native(2, 20, Some(record("one", 2, 20, 5))),
        ],
        // A declared contract with no capture, and a capture nothing declared.
        vec![native(1, 10, None)],
    ] {
        assert!(!check(bad, Some(CONTRACT)));
    }
    assert!(!check(
        vec![native(1, 10, Some(record("one", 1, 10, 5)))],
        None
    ));
    assert!(check(vec![native(1, 10, None)], None));
}

/// The read back is bounded: a log past the limit is refused by its size before it is read (a sparse file stands in).
#[test]
fn a_frame_log_past_the_read_limit_is_refused() {
    let (_dir, compat) = study();
    let mut capture = prepare(&CONTRACT, &compat, uid()).unwrap().0;
    bind_process(&capture, uid(), "boot", 500, 9).unwrap();
    write_log(&capture.dir, "a.csv", LOG, 0o600);
    let _writing = observed(&mut capture, "a.csv");
    std::fs::OpenOptions::new()
        .write(true)
        .open(capture.dir.join("a.csv"))
        .unwrap()
        .set_len(MAX_FRAME_LOG_BYTES + 1)
        .unwrap();
    let error = authenticate(&capture, uid(), "boot", (500, 9), 0).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("larger than the read-back limit"),
        "{error}"
    );
}

/// Every frame the runtime placed from the captured process is one of the log's own (PLAN T-06); the log above holds
/// one of 16.69 ms and one of 16.64 ms.
fn resident_frames_are_compared(
    archive: &Path,
    study_dir: &std::fs::File,
    record: &ManagedCaptureRecordV1,
) {
    use crate::autotune::research::{
        raw_archive::capture_matches,
        resident_observer::{archive::rewrite_for_test, guard_events},
    };
    let frame = |frametime_ms: f64, placed: bool| {
        let mut event = serde_json::json!({
            "kind": "frame", "at": 1,
            "event": {"elapsed_ms": 1, "frametime_ms": frametime_ms},
        });
        if placed {
            event["origin"] = serde_json::json!({
                "boot_id": "b", "clock": "monotonic", "epoch": 1, "generation": 1,
                "uncertainty_ns": 0, "acquired": true, "lost_before": 0,
            });
        }
        event
    };
    let matches = |pid: u32, events: Vec<serde_json::Value>| {
        rewrite_for_test(
            archive,
            guard_events::FILE,
            &[serde_json::json!({"pid": pid, "start_ticks": record.start_ticks, "events": events})],
        );
        capture_matches(study_dir, uid(), record)
    };
    let pid = record.pid;
    assert!(matches(
        pid,
        vec![frame(16.64, true), frame(16.69, true), frame(99.0, false)]
    ));
    assert!(
        !matches(pid, vec![frame(16.70, true)]),
        "a frame the log never had"
    );
    assert!(
        !matches(pid, vec![frame(16.69, true), frame(16.69, true)]),
        "more of one frame than the log holds"
    );
    assert!(
        matches(pid + 1, vec![frame(99.0, true)]),
        "another process's frames"
    );
}
