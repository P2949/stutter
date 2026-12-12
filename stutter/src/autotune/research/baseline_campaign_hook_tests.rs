//! The production-composed synthetic campaign over SIX parent arms with the real `FileProfileHook` editing real
//! per-arm `UserSettings.json` files. The screens run over all six, the pilots, confirmations and holdouts over the
//! two arms the screens kept; each study applies and restores its profile over exactly its own arms, every native
//! result seals the digest of the settings its arm's file actually had, and the independent verification binds
//! each result to its own arm's recorded digest.

use std::os::unix::fs::PermissionsExt;

use super::{baseline_campaign::NativeHost, *};
use crate::autotune::research::{
    ResearchTool,
    child_study::{Profile, Stage, StudyResult},
    funnel_driver::{FunnelDriver, RuleRegistry, production_inputs},
    profile_applier::{ProfileSpec, StudySettingsFile, ray_tracing_off},
    profile_hook::FileProfileHook,
    study_executor::ProfileFailure,
};

const SETTINGS: &str = r#"{"version":1,"data":[{"group_name":"/graphics/raytracing","options":[
{"name":"RayTracing","type":"bool","value":true},
{"name":"RayTracedReflections","type":"bool","value":true},
{"name":"RayTracedSunShadows","type":"bool","value":true},
{"name":"RayTracedLocalShadows","type":"bool","value":true},
{"name":"RayTracedPathTracing","type":"bool","value":false}]}]}"#;

const SIX: [ProtonSource; 6] = [
    ProtonSource::ValveStable,
    ProtonSource::ValveExperimental,
    ProtonSource::CachyOs,
    ProtonSource::CachyOsV3,
    ProtonSource::Ge,
    ProtonSource::Em,
];

fn spec(profile: Profile) -> Result<Option<ProfileSpec>, ProfileFailure> {
    super::baseline_campaign::PROFILE_NOW.with(|now| now.set(Some(profile)));
    Ok((profile != Profile::Long).then(ray_tracing_off))
}

thread_local! {
    static WORKER_TOKENS: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(Some(0)) };
}

fn idle() -> bool {
    false
}

struct Six {
    _root: tempfile::TempDir,
    settings: tempfile::TempDir,
    results: tempfile::TempDir,
    driver: FunnelDriver,
    parent: ResearchIntentV1,
    campaign: File,
}

fn six_arm_campaign() -> Six {
    six_arm_campaign_observed(None)
}

/// With a resident observer, every launch is also its own game process the host names.
fn six_arm_campaign_observed(
    resident: Option<crate::autotune::research::resident_observer::SharedResident>,
) -> Six {
    six_arm_campaign_of(resident, None, SETTINGS, |_| {}, |hook| hook)
}

fn six_arm_campaign_of(
    resident: Option<crate::autotune::research::resident_observer::SharedResident>,
    monitor: Option<crate::autotune::research::monitor_switch::SharedMonitorSwitch>,
    initial: &str,
    authorize: impl FnOnce(&mut ResearchIntentV1),
    configure: impl FnOnce(FileProfileHook) -> FileProfileHook,
) -> Six {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let results = tempfile::tempdir().unwrap();
    std::fs::set_permissions(results.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let settings = tempfile::tempdir().unwrap();
    let settings_root = std::fs::canonicalize(settings.path()).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let mut parent = parent();
    parent.tools = SIX
        .iter()
        .enumerate()
        .map(|(index, source)| ResearchTool {
            source: *source,
            identity_sha256: format!("{:064x}", index + 1),
        })
        .collect();
    parent.max_evidence_bytes = 256 * 1024 * 1024;
    parent.deadline_unix_seconds = parent.issued_unix_seconds + 40_000;
    parent.max_active_seconds = 28_000;
    parent.max_attempts = 400;
    authorize(&mut parent);
    let uid = crate::syscall::geteuid();
    let (mut files, mut arms) = (Vec::new(), Vec::new());
    for source in SIX {
        let dir = settings_root.join(source.dir_name());
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("UserSettings.json");
        std::fs::write(&path, initial).unwrap();
        files.push(StudySettingsFile::new(&settings_root, path, uid).unwrap());
        arms.push(source);
    }
    let hook = configure(FileProfileHook::new(files, spec, idle).with_arm_map(arms, Vec::new()));
    let rules: RuleRegistry = Default::default();
    let host = NativeHost {
        settings_root: Some(settings_root),
        results: results.path().to_path_buf(),
        intent: parent.clone(),
        current: None,
        launches: 0,
        cold_until_initialized: false,
        initialized: false,
        initializing: false,
        warms_prefix: true,
        initialization_launches: 0,
        screens_before_init: 0,
        processes: resident.is_some(),
        scheduled: None,
        treatment_now: Default::default(),
    };
    let results_root = results.path().to_path_buf();
    let mut now = parent.issued_unix_seconds + 1;
    let attempts = DriverStudyAttempts::new(
        campaign.try_clone().unwrap(),
        parent.clone(),
        Box::new(host),
        Box::new(move || {
            now += 1;
            now
        }),
        Box::new(|| Ok(())),
        Box::new(move |source| results_root.join(source.dir_name())),
        production_inputs(campaign.try_clone().unwrap(), parent.clone(), rules.clone()),
    );
    let attempts = match resident {
        Some(resident) => attempts.with_resident(resident),
        None => attempts,
    };
    let attempts = match monitor {
        // The stand-in worker holds what a test says it holds.
        Some(monitor) => {
            let tokens = WORKER_TOKENS.with(std::cell::Cell::get);
            attempts.with_monitor_switch(monitor, Box::new(move || tokens))
        }
        None => attempts,
    };
    let driver = FunnelDriver::new(
        &campaign,
        &parent,
        Box::new(hook),
        attempts,
        |_| None,
        rules,
    )
    .unwrap();
    Six {
        _root: root,
        settings,
        results,
        driver,
        parent,
        campaign,
    }
}

#[test]
fn six_parent_arms_narrowed_to_two_run_with_the_real_hook_and_every_result_binds_to_its_own_arms_settings()
 {
    use crate::autotune::research::driver::Step;
    let mut run = six_arm_campaign();
    let original = SETTINGS.as_bytes().to_vec();
    for _ in 0..40_000 {
        match run.driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => break,
            Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_) => panic!("stopped"),
            _ => {}
        }
    }
    let dispositions = run.driver.dispositions();
    assert!(
        dispositions
            .iter()
            .all(|d| d.result == Some(StudyResult::Qualified)),
        "{dispositions:?}"
    );
    // Every study restored what it edited: each arm's file is byte for byte what it was.
    for source in SIX {
        let path = run
            .settings
            .path()
            .join(source.dir_name())
            .join("UserSettings.json");
        assert_eq!(std::fs::read(&path).unwrap(), original, "{source:?}");
    }
    // Each study recorded digests for exactly the arms it ran.
    let campaign_path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let mut counts = std::collections::BTreeMap::<usize, Vec<Stage>>::new();
    for entry in std::fs::read_dir(campaign_path.join("studies"))
        .unwrap()
        .flatten()
    {
        let intent: ResearchIntentV1 =
            serde_json::from_slice(&std::fs::read(entry.path().join("intent.json")).unwrap())
                .unwrap();
        let recorded = crate::autotune::research::init_receipt::read_settings_receipt(
            &std::fs::read(
                entry
                    .path()
                    .join(crate::autotune::research::init_receipt::SETTINGS_RECEIPT),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            recorded.len(),
            intent.tools.len(),
            "one digest per arm the study ran"
        );
        let study = dispositions
            .iter()
            .find(|d| {
                d.study_sha256
                    .starts_with(entry.file_name().to_str().unwrap())
            })
            .unwrap();
        counts
            .entry(intent.tools.len())
            .or_default()
            .push(study.stage);
    }
    assert_eq!(
        counts.keys().copied().collect::<Vec<_>>(),
        [2, 6],
        "{counts:?}"
    );
    // The screens and the pilots (over every viable arm) ran across all six; confirmations and holdouts across two.
    assert!(
        counts[&6]
            .iter()
            .all(|stage| matches!(stage, Stage::Screen | Stage::Pilot))
    );
    assert!(counts[&2].iter().all(|stage| matches!(
        stage,
        Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs
    )));
    assert!(counts[&2].len() >= 4, "{counts:?}");
    // The independent verification binds each result to its own arm's digest and finds no problem.
    let results = run.results.path().to_path_buf();
    let verified = crate::autotune::research::child_verify::verify_children(
        &run.campaign,
        crate::syscall::geteuid(),
        &run.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap();
    assert!(
        verified.children.iter().all(|c| c.problem.is_none()),
        "{:?}",
        verified.children
    );
    assert!(verified.all_verified());
    // Scramble one two-arm study's record so that its second arm holds the first arm's digest: the digests differ per
    // arm (each arm's file is its own), so the result of the second arm no longer matches.
    let two = std::fs::read_dir(campaign_path.join("studies"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            let intent: ResearchIntentV1 =
                serde_json::from_slice(&std::fs::read(p.join("intent.json")).unwrap()).unwrap();
            intent.tools.len() == 2
        })
        .unwrap();
    let file = two.join(crate::autotune::research::init_receipt::SETTINGS_RECEIPT);
    let mut digests = crate::autotune::research::init_receipt::read_settings_receipt(
        &std::fs::read(&file).unwrap(),
    )
    .unwrap();
    digests[1] = "f".repeat(64);
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        &file,
        crate::autotune::research::init_receipt::settings_receipt_bytes(&digests).unwrap(),
    )
    .unwrap();
    let results = run.results.path().to_path_buf();
    let tampered = crate::autotune::research::child_verify::verify_children(
        &run.campaign,
        crate::syscall::geteuid(),
        &run.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap();
    assert!(tampered.children.iter().any(|c| c.problem.is_some()));
}

/// One-second intervals and GPU samples each attempt of the volume campaign is fed, and its frame events: a 64 second
/// benchmark at 144 frames a second.
const VOLUME_SECONDS: u64 = 1_200;
const VOLUME_FRAMES: u64 = 9_000;

/// The same six-arm funnel with the resident observer recording a long attempt's volume for every launch: every
/// study still qualifies inside its evidence budget, and every window is archived whole.
#[test]
fn six_arms_at_a_long_attempts_evidence_volume_stay_whole_and_inside_the_budget() {
    use crate::{
        autotune::research::{
            driver::Step,
            resident_observer::{SharedResident, WINDOWS_FILE, archive},
        },
        metrics::{IntervalRecord, LatencyHistogram},
        process_tree::TaskClass,
        recorder::{FrameEvent, GpuSample},
    };
    let resident: SharedResident = Default::default();
    let mut run = six_arm_campaign_observed(Some(resident.clone()));
    let mut histogram = LatencyHistogram::new();
    for _ in 0..50 {
        histogram.record(700_000);
    }
    let mut fed = std::collections::BTreeSet::new();
    let started = run.parent.issued_unix_seconds;
    let mut done = false;
    for _ in 0..40_000 {
        match run.driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => {
                done = true;
                break;
            }
            Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_) => panic!("stopped"),
            _ => {}
        }
        let mut observer = resident.lock().unwrap();
        let Some(target) = observer.target() else {
            continue;
        };
        if !fed.insert((target.pid.as_u32(), target.start_ticks)) {
            continue;
        }
        let record = IntervalRecord {
            psi_read: true,
            process_pid: Some(target.pid.as_u32()),
            process_start_ticks: Some(target.start_ticks),
            class: TaskClass::Game,
            samples: 50,
            max_ns: 700_000,
            histogram: histogram.snapshot(),
            ..Default::default()
        };
        for second in 0..VOLUME_SECONDS {
            observer.observe_intervals_at(std::slice::from_ref(&record), 0, started + second);
            observer.observe_gpu_at(
                &GpuSample {
                    elapsed_ms: second * 1_000,
                    render_node: Some("renderD128".into()),
                    gpu_busy_percent: Some(90),
                    vram_used_bytes: Some(4 << 30),
                    vram_total_bytes: Some(16 << 30),
                    ..Default::default()
                },
                started + second,
                Some(crate::autotune::research::resident_observer::guard_events::origin::fixture_origin()),
            );
        }
        for frame in 0..VOLUME_FRAMES {
            observer.observe_frame_at(
                &FrameEvent {
                    elapsed_ms: frame * 7,
                    frametime_ms: 6.9,
                },
                started + frame / 144,
                Some(crate::autotune::research::resident_observer::guard_events::origin::fixture_origin()),
            );
        }
    }
    assert!(done, "the funnel ended");
    assert!(
        run.driver
            .dispositions()
            .iter()
            .all(|d| d.result == Some(StudyResult::Qualified)),
        "{:?}",
        run.driver.dispositions()
    );
    let campaign_path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let mut windows = 0usize;
    let mut bytes = 0u64;
    for entry in std::fs::read_dir(campaign_path.join("studies"))
        .unwrap()
        .flatten()
    {
        let rows = archive::rows_for_test(&entry.path(), WINDOWS_FILE);
        // Every attempt's raw events are all there: the intervals, the GPU samples and the frames.
        if !rows.is_empty() {
            let events = archive::rows_for_test(
                &entry.path(),
                crate::autotune::research::resident_observer::guard_events::FILE,
            );
            assert_eq!(events.len(), rows.len());
            for attempt in &events {
                assert_eq!(
                    attempt["events"].as_array().unwrap().len() as u64,
                    2 * VOLUME_SECONDS + VOLUME_FRAMES
                );
            }
        }
        for row in &rows {
            assert_eq!(row["epochs_truncated"], false);
            assert_eq!(
                row["epochs"].as_array().unwrap().len() as u64,
                VOLUME_SECONDS
            );
        }
        windows += rows.len();
        for file in std::fs::read_dir(entry.path()).unwrap().flatten() {
            bytes += file.metadata().map_or(0, |meta| meta.len());
        }
    }
    assert_eq!(windows, fed.len(), "one window for every game observed");
    assert!(windows >= 36, "six arms ran: {windows}");
    assert!(bytes < run.parent.max_evidence_bytes, "{bytes}");
    eprintln!("volume: {windows} windows, {bytes} bytes");
}

#[path = "baseline_campaign_monitor_tests.rs"]
mod monitor_study;
#[path = "baseline_campaign_setting_tests.rs"]
mod native_setting;
