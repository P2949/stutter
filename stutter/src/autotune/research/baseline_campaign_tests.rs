//! One production-composed synthetic campaign: the real funnel, journals, child studies, executor, selection, replay
//! and reports, over a host that injects the world and writes real native result files. Nothing is measured here.

use std::{os::unix::fs::PermissionsExt, path::PathBuf};

use super::{latency_fixtures::FIXTURE_PID_BASE, *};
use crate::autotune::research::{
    child_study::StudyResult,
    cyberpunk::{
        CyberpunkBenchmarkCompletion, CyberpunkProcessIdentity, CyberpunkScenario,
        NativeBenchmarkFile, NativeBenchmarkMetrics,
    },
    funnel_driver::{FunnelDriver, production_inputs},
    loaded_runtime::{LoadedRuntime, RuntimeBinding, RuntimeWitness},
    study_executor::{ProfileFailure, ProfileHook},
};

/// The built-in benchmark is a fixed fly-through of this many seconds.
const SCENE_SECONDS: f64 = 64.25;

thread_local! {
    /// A campaign whose pressure control is driven through: its two attempts show a game process.
    pub(crate) static PRESSURE_FIXTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Whether the last launch was of an action study. Its sessions' windows are the acting stand-in's to write, so under
    /// the pressure fixture the host names no process for the observer to record them from.
    static ACTION_SESSION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// How long the fixture's controller holds an action before its restoration is accepted.
pub(crate) fn hold_seconds() -> u64 {
    if PRESSURE_FIXTURE.with(std::cell::Cell::get) {
        100
    } else {
        300
    }
}
thread_local! {
    /// The profile the study now running applied, so the stand-in game reports the resolution that profile asks for.
    pub(super) static PROFILE_NOW: std::cell::Cell<Option<crate::autotune::research::child_study::Profile>> =
        const { std::cell::Cell::new(None) };
}
thread_local! {
    /// Whether the stand-in game reports the rendered resolution in its summary (the real game does).
    pub(super) static REPORT_RESOLUTION: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// No settings file is touched; when `digest` is set the profile claims to have left every arm's file with it.
pub(super) struct NoProfiles {
    /// The digest every arm's settings file is left with (`None`: no profile is applied).
    pub(super) digest: Option<String>,
    pub(super) campaign_tools: usize,
    pub(super) arms: usize,
}
impl ProfileHook for NoProfiles {
    fn apply(
        &mut self,
        profile: crate::autotune::research::child_study::Profile,
    ) -> Result<bool, ProfileFailure> {
        PROFILE_NOW.with(|now| now.set(Some(profile)));
        Ok(self.digest.is_some())
    }
    fn apply_study(
        &mut self,
        study: &crate::autotune::research::child_study::ChildStudy,
    ) -> Result<bool, ProfileFailure> {
        use crate::autotune::research::child_study::StudyArms;
        self.arms = match study.arms() {
            StudyArms::All | StudyArms::Viable => self.campaign_tools,
            StudyArms::Pair => 2,
            StudyArms::Single | StudyArms::Listed => 1,
        };
        self.apply(study.profile)
    }
    fn applied_digests(&self) -> Vec<String> {
        self.digest
            .iter()
            .cycle()
            .take(if self.digest.is_some() { self.arms } else { 0 })
            .cloned()
            .collect()
    }
    fn recover(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    fn restore(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
}

/// Injects only the world: launching "runs" the game, polling returns a real result folder.
pub(super) struct NativeHost {
    /// Where each arm's `UserSettings.json` lives, when a real profile hook edits them (`None`: a fixed digest).
    pub(super) settings_root: Option<PathBuf>,
    pub(super) cold_until_initialized: bool,
    pub(super) initialized: bool,
    pub(super) initializing: bool,
    /// Whether an initialization launch actually leaves a warm prefix behind.
    pub(super) warms_prefix: bool,
    pub(super) initialization_launches: u32,
    pub(super) screens_before_init: u32,
    /// Whether every launch is its own game process the host can name (as a real launch is).
    pub(super) processes: bool,
    /// The treatment of each attempt of the running within-source study, as the driver gave the host.
    pub(super) scheduled: Option<Vec<crate::autotune::research::Treatment>>,
    /// The treatment of the attempt now running, for the readers a test hands the driver.
    pub(super) treatment_now:
        std::sync::Arc<std::sync::Mutex<Option<crate::autotune::research::Treatment>>>,
    pub(super) results: PathBuf,
    pub(super) intent: ResearchIntentV1,
    pub(super) current: Option<AttemptSlot>,
    pub(super) launches: u32,
}

impl NativeHost {
    fn fps(slot: &AttemptSlot) -> f64 {
        let base = match slot.arm {
            ProtonSource::Ge => 80.0,
            _ => 70.0,
        };
        base + f64::from(slot.index % 3) * 0.1
    }

    fn write_result(&self, slot: &AttemptSlot) -> CyberpunkBenchmarkCompletion {
        let fps = Self::fps(slot);
        let frames = (fps * SCENE_SECONDS).round() as usize;
        let arm_dir = self.results.join(slot.arm.dir_name());
        let name = format!("run-{:04}", slot.index);
        let run = arm_dir.join(&name);
        std::fs::create_dir_all(&run).unwrap();
        for dir in [&arm_dir, &run] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        // The game reports the resolution the applied profile asked for (as the real game does), never scaled.
        let (width, height) = PROFILE_NOW
            .with(std::cell::Cell::get)
            .and_then(crate::autotune::research::profile_applier::target_resolution)
            .unwrap_or((1920, 1080));
        let resolution = if REPORT_RESOLUTION.with(std::cell::Cell::get) {
            format!(r#","renderWidth":{width},"renderHeight":{height},"DRSEnabled":false"#)
        } else {
            String::new()
        };
        // The stand-in game reports the upscaler its own settings file selects.
        let upscaling = self.settings_root.as_ref().map_or(0, |root| {
            let path = root.join(slot.arm.dir_name()).join("UserSettings.json");
            u8::from(std::fs::read_to_string(path).unwrap().contains("FSR4")) * 7
        });
        let summary = format!(
            r#"{{"RootType":"worldBenchmarkSummary","Data":{{"averageFps":{fps},"frameNumber":{frames},"gameVersion":"2.5","presetName":"P","gpuName":"G","upscalingType":{upscaling},"rayTracingEnabled":false,"frameGenerationType":0,"verticalSync":false,"fpsClamp":0{resolution}}}}}"#
        );
        let mut csv = String::from("Frame index, Frame time (ms)\n");
        for index in 0..frames {
            csv.push_str(&format!("{index}, {:.6}\n", 1000.0 / fps));
        }
        std::fs::write(run.join("summary.json"), &summary).unwrap();
        std::fs::write(run.join("frames.csv"), &csv).unwrap();
        let context = crate::autotune::research::native_context::verify_frames(
            summary.as_bytes(),
            csv.as_bytes(),
        )
        .unwrap();
        let file = |file: &str, bytes: &[u8]| NativeBenchmarkFile {
            path: format!("{name}/{file}"),
            size_bytes: bytes.len() as u64,
            sha256: stutter_core::hash::sha256_hex(bytes),
        };
        let tool = self
            .intent
            .tools
            .iter()
            .find(|tool| tool.source == slot.arm)
            .unwrap();
        CyberpunkBenchmarkCompletion {
            schema_version: 1,
            app_id: self.intent.app_id,
            build_id: self.intent.build_id,
            scene: CyberpunkScenario::BuiltinBenchmark,
            settings_sha256: self.settings_root.as_ref().map_or_else(
                || "c".repeat(64),
                |root| {
                    let path = root.join(slot.arm.dir_name()).join("UserSettings.json");
                    stutter_core::hash::sha256_hex(&std::fs::read(path).unwrap())
                },
            ),
            proton_source: slot.arm,
            proton_identity_sha256: tool.identity_sha256.clone(),
            process: CyberpunkProcessIdentity {
                // A host that names its game processes records the very one it names.
                pid: stutter_core::ids::Pid::new(if self.processes {
                    FIXTURE_PID_BASE + self.launches.saturating_sub(1)
                } else {
                    4000 + slot.index
                }),
                start_ticks: if self.processes {
                    200 + u64::from(self.launches.saturating_sub(1))
                } else {
                    100 + u64::from(slot.index)
                },
                uid: self.intent.uid,
                app_id: self.intent.app_id,
                build_id: self.intent.build_id,
                executable_sha256: self.intent.game_executable_sha256.clone(),
            },
            started_unix_nanos: coherent::started_nanos().unwrap_or(1_000_000_000),
            completed_unix_nanos: coherent::completed_nanos().unwrap_or(2_000_000_000),
            result_directory: name.clone(),
            metrics: NativeBenchmarkMetrics {
                average_fps: fps,
                minimum_fps: None,
                maximum_fps: None,
            },
            context: Some(context),
            loaded_runtime: Some(LoadedRuntime {
                mapped_file_count: 3,
                wine_loaded: true,
                vkd3d_loaded: true,
                dxvk_loaded: true,
                proton_roots: vec!["/nix/store/aaa-proton/files".into()],
                runtime_paths_sha256: "a".repeat(64),
                ..RuntimeWitness::fixture_matched().runtime
            }),
            runtime_binding: Some(RuntimeBinding::Matched),
            managed_capture: None,
            display_sha256: Some("9".repeat(64)),
            files: vec![
                file("frames.csv", csv.as_bytes()),
                file("summary.json", summary.as_bytes()),
            ],
        }
    }
}
thread_local! {
    /// A health stop the stand-in host reports.
    pub(super) static HEALTH_STOP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl AttemptHost for NativeHost {
    #[rustfmt::skip]
    fn display_sha256(&mut self) -> Option<String> { Some("9".repeat(64)) }
    fn health_blocked(&mut self) -> bool {
        HEALTH_STOP.with(std::cell::Cell::get)
    }
    #[rustfmt::skip]
    fn runtime_witness(&mut self) -> Option<crate::autotune::research::loaded_runtime::RuntimeWitness> { Some(crate::autotune::research::loaded_runtime::RuntimeWitness::fixture_matched()) }
    fn check_prefixes(
        &mut self,
        _: &[ProtonSource],
    ) -> Result<Option<crate::autotune::research::prefix_identity::PrefixClass>, &'static str> {
        use crate::autotune::research::prefix_identity::PrefixClass::{Cold, Warm};
        Ok(Some(if self.cold_until_initialized && !self.initialized {
            Cold
        } else {
            Warm
        }))
    }
    fn attempt_index(&mut self) -> Option<u32> {
        self.current.as_ref().map(|slot| slot.index)
    }
    #[rustfmt::skip]
    fn take_thermal(&mut self) -> Option<crate::autotune::research::thermal::ThermalContext> { crate::autotune::research::thermal::ThermalContext::steady_fixture() }
    fn game_process(&mut self) -> Option<crate::autotune::research::action_child::ChildTarget> {
        let observed_by_fixture = PRESSURE_FIXTURE.with(std::cell::Cell::get)
            && ACTION_SESSION.with(std::cell::Cell::get)
            && self
                .scheduled
                .as_ref()
                .is_some_and(|slots| slots.len() != 2);
        ((self.processes && !observed_by_fixture)
            || (PRESSURE_FIXTURE.with(std::cell::Cell::get)
                && self
                    .scheduled
                    .as_ref()
                    .is_some_and(|slots| slots.len() == 2)))
        .then(|| crate::autotune::research::action_child::ChildTarget {
            pid: stutter_core::ids::Pid::new(FIXTURE_PID_BASE + self.launches.saturating_sub(1)),
            start_ticks: 200 + u64::from(self.launches.saturating_sub(1)),
            uid: crate::syscall::geteuid(),
        })
    }
    fn set_treatments(&mut self, treatments: Option<Vec<crate::autotune::research::Treatment>>) {
        self.scheduled = treatments;
    }
    fn attempt_treatment(&mut self) -> Option<crate::autotune::research::Treatment> {
        let index = self.current.as_ref()?.index as usize;
        self.scheduled.as_ref()?.get(index).copied()
    }
    fn safe_window(&mut self) -> bool {
        true
    }
    fn arm_spec(&mut self, _: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        Ok(ArmSpec {
            tool_dir: "/t".into(),
            study_compat_data: "/s".into(),
            arm_env: Default::default(),
            steamapps: "/a".into(),
            proton_manifest: "/m".into(),
        })
    }
    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()> {
        six::note_child(context.intent.child_study_sha256.as_deref());
        coherent::launched();
        ACTION_SESSION.with(|now| {
            now.set(matches!(
                context.intent.treatment,
                Some(crate::autotune::research::TreatmentSpec::Action(_))
            ))
        });
        self.launches += 1;
        self.current = Some(slot.clone());
        let now = self.attempt_treatment();
        *self.treatment_now.lock().unwrap() = now;
        self.initializing = context.intent.initialization;
        if self.initializing {
            self.initialization_launches += 1;
        } else if self.cold_until_initialized && !self.initialized {
            self.screens_before_init += 1;
        }
        self.current = Some(slot.clone());
        Ok(())
    }
    fn poll(&mut self) -> Progress {
        let slot = self.current.clone().expect("polled before launch");
        if let Some(progress) = six::on_poll(&slot, self.attempt_treatment()) {
            return progress;
        }
        if self.initializing {
            // The game created its prefix and was stopped: nothing was measured.
            self.initialized = self.warms_prefix;
            return Progress::Finished {
                evidence: Box::new(AttemptEvidenceV1 {
                    identity: None,
                    thermal: crate::autotune::research::thermal::ThermalContext::steady_fixture(),
                    long_session: None,
                    schema_version: 1,
                    slot_index: slot.index,
                    average_fps: 1.0,
                    native_completion: None,
                }),
            };
        }
        let native = self.write_result(&slot);
        Progress::Finished {
            evidence: Box::new(AttemptEvidenceV1 {
                identity: None,
                thermal: crate::autotune::research::thermal::ThermalContext::steady_fixture(),
                long_session: None,
                schema_version: 1,
                slot_index: slot.index,
                average_fps: native.metrics.average_fps,
                native_completion: Some(Box::new(native)),
            }),
        }
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

fn composed(
    init_arms: Vec<ProtonSource>,
    warms_prefix: bool,
    profile_digest: Option<String>,
    edit: &dyn Fn(&mut ResearchIntentV1),
) -> (
    tempfile::TempDir,
    tempfile::TempDir,
    FunnelDriver,
    ResearchIntentV1,
    File,
) {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let results = tempfile::tempdir().unwrap();
    std::fs::set_permissions(results.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let mut parent = parent();
    parent.prefix_init_arms = init_arms;
    parent.max_evidence_bytes = 256 * 1024 * 1024;
    parent.deadline_unix_seconds = parent.issued_unix_seconds + 40_000;
    parent.max_active_seconds = 28_000;
    parent.max_attempts = 400;
    edit(&mut parent);
    let rules: crate::autotune::research::funnel_driver::RuleRegistry = Default::default();
    let host = NativeHost {
        results: results.path().to_path_buf(),
        intent: parent.clone(),
        current: None,
        launches: 0,
        settings_root: None,
        cold_until_initialized: !parent.prefix_init_arms.is_empty(),
        initialized: false,
        initializing: false,
        warms_prefix,
        initialization_launches: 0,
        screens_before_init: 0,
        processes: false,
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
    let driver = FunnelDriver::new(
        &campaign,
        &parent,
        Box::new(NoProfiles {
            digest: profile_digest,
            campaign_tools: parent.tools.len(),
            arms: 0,
        }),
        attempts,
        |_| None,
        rules,
    )
    .unwrap();
    (root, results, driver, parent, campaign)
}

pub(super) struct Finished {
    pub(super) _root: tempfile::TempDir,
    pub(super) results: tempfile::TempDir,
    pub(super) driver: FunnelDriver,
    pub(super) parent: ResearchIntentV1,
    pub(super) campaign: File,
}

/// Run the composed funnel until every study has a recorded decision.
pub(super) fn run_campaign() -> Finished {
    run_campaign_with(Vec::new(), true)
}

fn run_campaign_with_profile(digest: Option<String>) -> Finished {
    run_campaign_full(Vec::new(), true, digest)
}

fn run_campaign_with(init_arms: Vec<ProtonSource>, warms_prefix: bool) -> Finished {
    run_campaign_full(init_arms, warms_prefix, Some("c".repeat(64)))
}

fn run_campaign_full(
    init_arms: Vec<ProtonSource>,
    warms_prefix: bool,
    profile_digest: Option<String>,
) -> Finished {
    let (root, results, mut driver, parent, campaign) =
        composed(init_arms, warms_prefix, profile_digest, &|_| {});
    for _ in 0..4000 {
        match driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => {
                return Finished {
                    _root: root,
                    results,
                    driver,
                    parent,
                    campaign,
                };
            }
            stopped @ (Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_)) => {
                panic!(
                    "the campaign stopped early: {stopped:?} after {:?}",
                    driver.dispositions()
                )
            }
            _ => {}
        }
    }
    panic!("the campaign never finished");
}

pub(super) fn verify(
    run: &Finished,
) -> crate::autotune::research::child_verify::ChildrenVerification {
    let results_root = run.results.path().to_path_buf();
    crate::autotune::research::child_verify::verify_children(
        &run.campaign,
        crate::syscall::geteuid(),
        &run.parent,
        &move |source| results_root.join(source.dir_name()),
    )
    .unwrap()
}

#[test]
fn the_production_funnel_qualifies_screens_pilots_confirmations_and_holdouts_over_real_native_files()
 {
    let run = run_campaign();
    let all = run.driver.dispositions();
    assert_eq!(
        all.len(),
        8,
        "two profiles across screen, pilot, confirmation and holdout"
    );
    assert!(
        all.iter().all(|d| d.result == Some(StudyResult::Qualified)),
        "every baseline study qualifies over real native files: {all:?}"
    );
    // Independent verification: every child rebuilds from its own sealed journal, evidence and raw
    // native files, with the runtime matched and no problem, and each holdout says whether it replicated.
    let verified = verify(&run);
    assert!(verified.missing.is_empty());
    assert_eq!(verified.children.len(), 8);
    for child in &verified.children {
        assert_eq!(child.problem, None, "{}", child.study);
        assert!(child.reconstruction && child.raw_files_verified && child.runtime_matched);
        // Every study stood on the 99th-percentile frame time: the real frame files have a known population,
        // and the confirmation and holdout kept the metric their pilot froze.
        let report = child
            .report
            .as_ref()
            .expect("a verified child has its report");
        assert_eq!(
            report["primary_metric"], "native_p99_frame_ms",
            "{}",
            child.study
        );
    }
    assert_eq!(
        verified
            .children
            .iter()
            .filter(|c| c.replication.is_some())
            .count(),
        2,
        "each holdout names whether it replicated its confirmation"
    );
}

#[test]
fn the_campaigns_own_raw_copy_is_what_is_verified_and_tampering_with_it_is_found() {
    let run = run_campaign();
    // The prefix's results directory is not the campaign's to control: once the sealed files are
    // archived, rotating or editing it changes nothing about verification.
    let victim = std::fs::read_dir(run.results.path().join("ge"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("frames.csv");
    let mut bytes = std::fs::read(&victim).unwrap();
    bytes[40] ^= 1;
    std::fs::write(&victim, bytes).unwrap();
    std::fs::remove_dir_all(run.results.path().join("valve_stable")).unwrap();
    let verified = verify(&run);
    assert!(
        verified
            .children
            .iter()
            .all(|child| child.problem.is_none() && child.raw_files_verified),
        "verification stands on the archived copy"
    );

    // Editing the archived copy is found.
    let campaign_path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let archived = std::fs::read_dir(campaign_path.join("studies"))
        .unwrap()
        .flatten()
        .map(|study| study.path().join("raw/ge"))
        .find(|path| path.is_dir())
        .unwrap();
    let frames = std::fs::read_dir(&archived)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("frames.csv");
    let mut bytes = std::fs::read(&frames).unwrap();
    bytes[40] ^= 1;
    std::fs::set_permissions(&frames, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&frames, bytes).unwrap();
    let verified = verify(&run);
    assert!(
        verified
            .children
            .iter()
            .any(|child| child.problem.is_some() || !child.raw_files_verified),
        "a tampered archive copy must not verify"
    );
}

#[test]
fn a_cold_arm_is_initialized_by_its_own_study_before_any_screen_and_the_campaign_then_verifies() {
    let run = run_campaign_with(vec![ProtonSource::Ge], true);
    let all = run.driver.dispositions();
    assert_eq!(
        all.len(),
        9,
        "the initialization study joins the baseline eight"
    );
    assert!(
        all.iter().all(|d| d.result == Some(StudyResult::Qualified)),
        "{all:?}"
    );
    // It runs first, and nothing measured ran on the cold prefix.
    assert_eq!(
        all[0].stage,
        crate::autotune::research::child_study::Stage::Init
    );
    let verified = verify(&run);
    assert_eq!(verified.children.len(), 9);
    assert!(verified.missing.is_empty() && verified.budget_problem.is_none());
    for child in &verified.children {
        assert_eq!(child.problem, None, "{}", child.study);
    }
    assert!(verified.all_verified());
}

#[test]
fn an_initialization_that_leaves_the_prefix_cold_blocks_every_screen_rather_than_comparing_cold_prefixes()
 {
    use crate::autotune::research::child_study::Stage;
    let run = run_campaign_with(vec![ProtonSource::Ge], false);
    let all = run.driver.dispositions();
    let init = &all[0];
    assert_eq!(init.stage, Stage::Init);
    assert_eq!(init.result, Some(StudyResult::Unqualified));
    assert_eq!(init.reason, "InitializationUnproven");
    // Nothing that depends on it ran: every other study is blocked by its predecessor.
    assert!(
        all[1..].iter().all(
            |d| d.result == Some(StudyResult::Blocked) && d.reason == "PredecessorNotQualified"
        ),
        "{all:?}"
    );
}

#[test]
fn every_result_must_have_run_with_the_settings_the_applied_profile_left() {
    use crate::autotune::research::child_study::Stage;
    // The synthetic results seal this settings hash; a profile that left exactly it conforms.
    let ran_with = "c".repeat(64);
    let run = run_campaign_with_profile(Some(ran_with.clone()));
    let all = run.driver.dispositions();
    assert!(
        all.iter().all(|d| d.result == Some(StudyResult::Qualified)),
        "{all:?}"
    );
    let verified = verify(&run);
    assert!(verified.all_verified());
    assert!(verified.children.iter().all(|c| c.problem.is_none()));

    // A recorded digest list that does not contain what a result ran with is found offline: the study
    // can no longer be the qualified one it claims to be.
    let campaign_path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let screen = std::fs::read_dir(campaign_path.join("studies"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.join(crate::autotune::research::init_receipt::SETTINGS_RECEIPT)
                .is_file()
        })
        .expect("a study recorded the settings its profile left");
    let receipt = screen.join(crate::autotune::research::init_receipt::SETTINGS_RECEIPT);
    std::fs::set_permissions(&receipt, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        &receipt,
        crate::autotune::research::init_receipt::settings_receipt_bytes(&["e".repeat(64)]).unwrap(),
    )
    .unwrap();
    let tampered = verify(&run);
    assert!(
        tampered.children.iter().any(|c| c.problem.is_some()),
        "a result that ran with other settings must not verify as qualified"
    );
    let _ = Stage::Screen;
}

#[path = "baseline_campaign_settings_tests.rs"]
mod settings_tests;

/// The campaign with all six authorized builds.
#[path = "baseline_campaign_six_tests.rs"]
pub(crate) mod six;

#[path = "baseline_campaign_diagnosis_tests.rs"]
mod diagnosis;

#[path = "baseline_campaign_coherent_tests.rs"]
pub(crate) mod coherent;
