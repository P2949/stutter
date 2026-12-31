//! The native setting study's treatment rules.

use super::*;
use crate::autotune::research::{
    functional_probe::Functional,
    profile_applier::{
        Recovery, Refusal, StudySettingsFile, apply_variants_guarded, cpu_profile, recover_guarded,
        restore_guarded, select_guarded,
    },
    profile_mappings::Mappings,
};

fn value(factor: ResearchFactor, value: &str) -> NativeValue {
    NativeValue {
        factor,
        value: value.to_owned(),
        mode: None,
    }
}

#[test]
fn every_native_factor_names_one_plain_on_value_and_nothing_else_does() {
    use ResearchFactor::{NativeFrameGeneration as Fg, NativeUpscaler as Up, NtSync};
    assert!(validate(&[NtSync], &[]).is_ok());
    assert!(validate(&[Up, NtSync], &[value(Up, "FSR4")]).is_ok());
    for (factors, values) in [
        (vec![Up], vec![]),
        (vec![Up], vec![value(Up, "FSR4"), value(Up, "FSR3")]),
        (vec![Up], vec![value(Up, "off")]),
        (vec![Up], vec![value(Up, "")]),
        (vec![Up], vec![value(Up, "a\nb")]),
        (vec![NtSync], vec![value(NtSync, "x")]),
        (vec![NtSync], vec![value(Fg, "FSR3")]),
    ] {
        assert!(validate(&factors, &values).is_err(), "{values:?}");
    }
}

const SETTINGS: &str = r#"{"data":[
{"group_name":"/graphics/raytracing","options":[
{"name":"RayTracing","type":"bool","value":true},
{"name":"RayTracedReflections","type":"bool","value":true},
{"name":"RayTracedSunShadows","type":"bool","value":true},
{"name":"RayTracedLocalShadows","type":"bool","value":true},
{"name":"RayTracedPathTracing","type":"bool","value":false}]},
{"group_name":"/video/display","options":[
{"name":"Resolution","type":"string_list","value":"1920x1080","index":3},{"name":"VSync","type":"string_list","value":"UI-Settings-Video-QualitySetting-Off","index":0},{"name":"MaximumFPS_OnOff","type":"bool","value":true}]},
{"group_name":"/graphics/presets","options":[
{"name":"ResolutionScaling","type":"string_list","value":"Off","index":0},
{"name":"FrameGeneration","type":"string_list","value":"Off","index":0}]}]}"#;

fn study_file(root: &std::path::Path) -> (StudySettingsFile, std::path::PathBuf) {
    let root = std::fs::canonicalize(root).unwrap();
    let path = root.join("UserSettings.json");
    std::fs::write(&path, SETTINGS).unwrap();
    let file = StudySettingsFile::new(&root, path.clone(), crate::syscall::geteuid()).unwrap();
    (file, path)
}

/// Mappings as observed from a file whose upscaler is selected.
fn mappings() -> Mappings {
    let mut known = Mappings::observe(SETTINGS.as_bytes()).unwrap();
    let selected = SETTINGS.replace(
        r#""ResolutionScaling","type":"string_list","value":"Off","index":0"#,
        r#""ResolutionScaling","type":"string_list","value":"FSR4","index":5"#,
    );
    known
        .merge(&Mappings::observe(selected.as_bytes()).unwrap())
        .unwrap();
    known
}

#[test]
fn both_sides_are_switched_and_either_one_left_by_a_crash_is_recovered() {
    let root = tempfile::tempdir().unwrap();
    let (file, path) = study_file(root.path());
    let base = cpu_profile();
    let on = on_spec(&base, &value(ResearchFactor::NativeUpscaler, "FSR4")).unwrap();
    let (base, on) = (mappings().resolve(base), mappings().resolve(on));
    let idle = || false;
    let applied = apply_variants_guarded(&file, &base, Some(&on), &idle).unwrap();
    let [off_sha, on_sha] = applied.variant_sha256().unwrap();
    let now = || stutter_core::hash::sha256_hex(&std::fs::read(&path).unwrap());
    assert_eq!(now(), off_sha);
    select_guarded(&file, &applied, true, &idle).unwrap();
    assert_eq!(now(), on_sha);
    assert!(std::fs::read_to_string(&path).unwrap().contains("FSR4"));
    assert_eq!(
        select_guarded(&file, &applied, false, &|| true),
        Err(Refusal::GameRunning)
    );
    select_guarded(&file, &applied, false, &idle).unwrap();
    assert_eq!(now(), off_sha);
    // A crash with the on side in place: the original comes back.
    select_guarded(&file, &applied, true, &idle).unwrap();
    drop(applied);
    assert_eq!(recover_guarded(&file, &idle), Ok(Recovery::Restored));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SETTINGS);

    // Bytes neither side wrote are never overwritten, by a switch or a restore.
    let applied = apply_variants_guarded(&file, &base, Some(&on), &idle).unwrap();
    std::fs::write(&path, "{}").unwrap();
    assert_eq!(
        select_guarded(&file, &applied, true, &idle),
        Err(Refusal::RestoreMismatch)
    );
    assert_eq!(
        restore_guarded(&file, &applied, &idle),
        Err(Refusal::RestoreMismatch)
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
}

#[test]
fn an_unobserved_on_value_blocks_before_anything_is_written() {
    let root = tempfile::tempdir().unwrap();
    let (file, path) = study_file(root.path());
    let base = cpu_profile();
    let on = on_spec(&base, &value(ResearchFactor::NativeFrameGeneration, "FSR3")).unwrap();
    let refused = apply_variants_guarded(
        &file,
        &mappings().resolve(base),
        Some(&mappings().resolve(on)),
        &|| false,
    );
    assert!(
        matches!(refused, Err(Refusal::BlockedProfileMapping(ref label)) if label.ends_with("FrameGeneration")),
        "{refused:?}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), SETTINGS);
    assert!(!crate::autotune::research::profile_applier::pending_edit(
        &path
    ));
}

#[test]
fn a_side_is_held_to_its_own_file_and_nothing_proves_an_empty_study() {
    let recorded = vec!["a".repeat(64), "b".repeat(64)];
    assert_eq!(
        expected_digest(&recorded, Treatment::Off),
        Some(recorded[0].as_str())
    );
    assert_eq!(
        expected_digest(&recorded, Treatment::On),
        Some(recorded[1].as_str())
    );
    assert_eq!(expected_digest(&recorded[..1], Treatment::On), None);
    let same = vec!["a".repeat(64), "a".repeat(64)];
    assert_eq!(expected_digest(&same, Treatment::Off), None);
    assert!(!proven(Some(true), Some(Functional::NotObserved)));
    assert!(!proven(
        Some(false),
        Some(Functional::GameReportedSelection)
    ));
    assert!(proven(Some(true), Some(Functional::GameReportedSelection)));
}

#[test]
fn a_quality_mode_is_a_second_edit_of_the_upscalers_on_side_only() {
    use ResearchFactor::{NativeFrameGeneration as Fg, NativeUpscaler as Up};
    let moded = |factor, option: &str| NativeValue {
        mode: Some(NativeMode {
            option: option.to_owned(),
            value: "Balanced".to_owned(),
        }),
        ..value(factor, "FSR4")
    };
    assert!(validate(&[Up], &[moded(Up, "FSR4")]).is_ok());
    assert!(validate(&[Up], &[moded(Up, "DLSS")]).is_err());
    assert!(validate(&[Fg], &[moded(Fg, "FSR4")]).is_err());
    let spec = on_spec(&cpu_profile(), &moded(Up, "FSR4")).unwrap();
    let names: Vec<_> = spec.edits.iter().map(|edit| edit.name).collect();
    assert_eq!(
        names
            .iter()
            .filter(|name| **name == "ResolutionScaling")
            .count(),
        1
    );
    assert!(names.contains(&"FSR4"));
}
