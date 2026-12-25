//! The campaign's own compiles: the compile diagnosis case and the outside work of an action study.

use super::*;

#[test]
fn a_compile_case_compiles_only_while_its_attempt_runs_and_keeps_what_was_finished() {
    use crate::autotune::research::oracle_cases::diagnosis_case::{
        DiagnosisCase, compile_load::CompileCase,
    };
    let mut rig = rig();
    // Any file stands for the compiler here: the rig's worker is a spinner, not a compile.
    let compiler = rig.root.path().join("cc");
    std::fs::write(&compiler, "stand-in").unwrap();
    let compile = CompileCase {
        compiler,
        compiler_sha256: stutter_core::hash::sha256_hex(b"stand-in"),
    };
    let mut authorized = parent();
    authorized.compile_case = Some(compile.clone());
    rig.attempts.parent.compile_case = Some(compile);
    let study = plan(&authorized)
        .unwrap()
        .into_iter()
        .find(|study| study.stage == Stage::Diagnosis(DiagnosisCase::Compile))
        .expect("planned with a named compiler");
    let dir = rig
        .root
        .path()
        .join("studies")
        .join(&study.study_sha256[..16]);
    std::fs::create_dir_all(&dir).unwrap();
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    rig.attempts.tick_pressure(&study, 1_000, true);
    assert!(rig.attempts.pressure.diagnosis_loading());
    let work = dir.join("diagnosis-compile");
    std::fs::write(work.join("done-1"), "3").unwrap();
    rig.attempts.tick_pressure(&study, 1_060, false);
    assert!(!rig.attempts.pressure.diagnosis_loading());
    assert_eq!(rig.attempts.pressure.diagnosis.finished_units(), Some(3));
    assert!(!work.exists(), "the private directory is removed");
    // A compiler that is not the one authorized starts nothing.
    std::fs::write(rig.root.path().join("cc"), "another").unwrap();
    rig.attempts.tick_pressure(&study, 1_070, true);
    assert!(!rig.attempts.pressure.diagnosis_loading());
}

#[test]
fn an_action_study_with_a_named_compiler_measures_outside_work_on_both_sides() {
    use crate::autotune::research::oracle_cases::diagnosis_case::compile_load::CompileCase;
    let mut rig = rig();
    let compiler = rig.root.path().join("cc");
    std::fs::write(&compiler, "stand-in").unwrap();
    let compile = CompileCase {
        compiler,
        compiler_sha256: stutter_core::hash::sha256_hex(b"stand-in"),
    };
    rig.attempts.parent.compile_case = Some(compile);
    let study = plan(&parent())
        .unwrap()
        .into_iter()
        .find(|study| matches!(study.stage, Stage::Action(_)))
        .expect("an action study");
    let dir = rig
        .root
        .path()
        .join("studies")
        .join(&study.study_sha256[..16]);
    std::fs::create_dir_all(&dir).unwrap();
    let work = dir.join("outside-compile");
    for (slot, treatment, from, units) in [
        (0, Treatment::Off, 1_000u64, "4"),
        (1, Treatment::On, 2_000, "1"),
    ] {
        {
            let mut seen = rig.seen.lock().unwrap();
            seen.treatment = Some(treatment);
            seen.index = Some(slot);
        }
        rig.attempts.tick_pressure(&study, from, true);
        std::fs::write(work.join("done-1"), units).unwrap();
        rig.attempts.tick_pressure(&study, from + 100, false);
        assert!(!work.exists());
    }
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = std::fs::File::open(&dir).unwrap();
    rig.attempts.seal_outside_work(&study, &handle).unwrap();
    let rows = crate::autotune::research::report_store::read_private(
        &handle,
        "outside-work.json",
        crate::syscall::geteuid(),
    )
    .expect("recorded");
    let rows: Vec<serde_json::Value> = serde_json::from_slice(&rows).unwrap();
    assert_eq!(rows.len(), 2);
    for (row, (side, units)) in rows.iter().zip([("off", 4), ("on", 1)]) {
        assert_eq!(row["treatment"], side);
        assert_eq!(row["units"], units);
        assert_eq!(row["load_seconds"], 100);
    }
}

/// Outside work that a health stop ended is not compiled a second time for the same try: that would be a second row for
/// one attempt and a fresh time budget (PLAN Q-08).
#[test]
fn interrupted_outside_work_does_not_start_again_for_the_same_try() {
    use crate::autotune::research::oracle_cases::diagnosis_case::compile_load::CompileCase;
    let mut rig = rig();
    let compiler = rig.root.path().join("cc");
    std::fs::write(&compiler, "stand-in").unwrap();
    rig.attempts.parent.compile_case = Some(CompileCase {
        compiler,
        compiler_sha256: stutter_core::hash::sha256_hex(b"stand-in"),
    });
    let study = plan(&parent())
        .unwrap()
        .into_iter()
        .find(|study| matches!(study.stage, Stage::Action(_)))
        .expect("an action study");
    let dir = rig
        .root
        .path()
        .join("studies")
        .join(&study.study_sha256[..16]);
    std::fs::create_dir_all(&dir).unwrap();
    let work = dir.join("outside-compile");
    rig.seen.lock().unwrap().treatment = Some(Treatment::On);
    rig.attempts.tick_pressure(&study, 1_000, true);
    assert!(work.exists(), "compiling");
    rig.seen.lock().unwrap().health_blocked = true;
    rig.attempts.tick_pressure(&study, 1_010, true);
    rig.seen.lock().unwrap().health_blocked = false;
    rig.attempts.tick_pressure(&study, 1_020, true);
    assert!(!work.exists(), "the same try compiled twice");
    rig.seen.lock().unwrap().index = Some(3);
    rig.attempts.tick_pressure(&study, 1_100, true);
    assert!(work.exists(), "another attempt is its own");
}
