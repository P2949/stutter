//! The six-arm campaign with the game's own upscaler as a study: the real hook switches one build's settings file
//! between attempts, and the study is judged from the per-side files and the stand-in game's own report.

use super::*;
use crate::autotune::research::{
    ResearchFactor, child_verify::verify_children, driver::Step, init_receipt,
    native_settings::NativeValue, profile_mappings::Mappings,
};

pub(super) const WITH_PRESETS: &str = r#"{"version":1,"data":[{"group_name":"/graphics/raytracing","options":[
{"name":"RayTracing","type":"bool","value":true},
{"name":"RayTracedReflections","type":"bool","value":true},
{"name":"RayTracedSunShadows","type":"bool","value":true},
{"name":"RayTracedLocalShadows","type":"bool","value":true},
{"name":"RayTracedPathTracing","type":"bool","value":false}]},
{"group_name":"/graphics/presets","options":[
{"name":"ResolutionScaling","type":"string_list","value":"Off","index":0}]}]}"#;

fn campaign(observed_on_value: bool) -> Six {
    let mut known = Mappings::observe(WITH_PRESETS.as_bytes()).unwrap();
    if observed_on_value {
        let selected = WITH_PRESETS.replace(r#""Off","index":0"#, r#""FSR4","index":5"#);
        known
            .merge(&Mappings::observe(selected.as_bytes()).unwrap())
            .unwrap();
    }
    let values = vec![NativeValue {
        factor: ResearchFactor::NativeUpscaler,
        value: "FSR4".to_owned(),
        mode: None,
    }];
    let authorized = values.clone();
    six_arm_campaign_of(
        None,
        None,
        WITH_PRESETS,
        move |parent| {
            parent.factors = vec![ResearchFactor::NativeUpscaler];
            parent.native_values = authorized;
        },
        move |hook| hook.with_mappings(known).with_native_values(values),
    )
}

fn run_to_end(run: &mut Six) {
    for _ in 0..40_000 {
        match run.driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => return,
            Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_) => panic!("stopped"),
            _ => {}
        }
    }
    panic!("the campaign did not end");
}

fn setting_study(run: &Six) -> (StudyResult, String, std::path::PathBuf) {
    let disposition = run
        .driver
        .dispositions()
        .into_iter()
        .find(|d| matches!(d.stage, Stage::Feature(_)))
        .expect("a setting study");
    let campaign = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let dir = std::fs::read_dir(campaign.join("studies"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            disposition
                .study_sha256
                .starts_with(path.file_name().unwrap().to_str().unwrap())
        });
    (
        disposition.result.expect("decided"),
        disposition.reason.to_owned(),
        dir.unwrap_or_default(),
    )
}

fn assert_restored(run: &Six) {
    for source in SIX {
        let path = run
            .settings
            .path()
            .join(source.dir_name())
            .join("UserSettings.json");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            WITH_PRESETS,
            "{source:?}"
        );
    }
}

fn problems(run: &Six) -> Vec<String> {
    let results = run.results.path().to_path_buf();
    verify_children(
        &run.campaign,
        crate::syscall::geteuid(),
        &run.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap()
    .children
    .into_iter()
    .filter_map(|child| child.problem.map(|problem| problem.to_string()))
    .collect()
}

#[test]
fn the_upscaler_study_switches_the_setting_between_attempts_and_replays_from_its_records() {
    let mut run = campaign(true);
    run_to_end(&mut run);
    let (result, reason, dir) = setting_study(&run);
    assert_eq!(
        (result, reason.as_str()),
        (StudyResult::Qualified, ""),
        "{:?}",
        run.driver.dispositions()
    );
    assert_restored(&run);
    let receipt = dir.join(init_receipt::SETTINGS_RECEIPT);
    let recorded = init_receipt::read_settings_receipt(&std::fs::read(&receipt).unwrap()).unwrap();
    assert_eq!(recorded.len(), 2, "off then on");
    assert_ne!(recorded[0], recorded[1]);
    assert_eq!(problems(&run), Vec::<String>::new());
    // With the two sides' records exchanged, no attempt ran the file of its own side.
    std::fs::set_permissions(&receipt, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(
        &receipt,
        init_receipt::settings_receipt_bytes(&[recorded[1].clone(), recorded[0].clone()]).unwrap(),
    )
    .unwrap();
    assert!(!problems(&run).is_empty());
}

#[test]
fn an_on_value_never_observed_blocks_the_upscaler_study_with_nothing_edited() {
    let mut run = campaign(false);
    run_to_end(&mut run);
    let (result, reason, _) = setting_study(&run);
    assert_eq!(
        (result, reason.as_str()),
        (StudyResult::Blocked, "BlockedProfileMapping")
    );
    assert_restored(&run);
}
