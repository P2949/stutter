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
        max_throughput_loss_percent: 25,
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
        max_throughput_loss_percent: 25,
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
        max_throughput_loss_percent: 25,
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

/// D2 confines the game's scope only when the campaign asks, in the control attempt as in the treated one, and a driver
/// that was killed while it was confined leaves a record the next one settles.
#[test]
fn d2_confines_both_arms_only_when_asked_and_a_killed_drivers_confinement_is_settled() {
    use crate::autotune::research::{
        diagnosis_confine::{fake::Rig as Unit, split},
        driver_attempts::pressure::smt_siblings,
        oracle_cases::diagnosis_case::DiagnosisCase,
    };
    let online = std::fs::read_to_string("/sys/devices/system/cpu/online").unwrap();
    let online = online.trim();
    // With one physical core there is nothing to split.
    if split(
        &crate::topology::parse_cpu_list(online).unwrap(),
        &smt_siblings,
        4,
    )
    .is_none()
    {
        return;
    }
    let unit = Unit::with_mask(online);
    let record = |rig: &Rig| rig.root.path().join("diagnosis-confinement.json").exists();
    let mut rig = rig();
    rig.attempts.pressure.diagnosis.unit_cpus = Some(unit.host.clone());
    let study = |case| {
        plan(&parent())
            .unwrap()
            .into_iter()
            .find(|study| study.stage == Stage::Diagnosis(case))
            .unwrap()
    };
    let separated = study(DiagnosisCase::Separated);
    rig.seen.lock().unwrap().game = Some(unit.game());
    let tick = |rig: &mut Rig, attempt, treatment, now, running| {
        rig.seen.lock().unwrap().index = Some(attempt);
        rig.seen.lock().unwrap().treatment = Some(treatment);
        rig.attempts.tick_pressure(&separated, now, running);
    };
    tick(&mut rig, 1, Treatment::Off, 1_000, true);
    assert!(unit.writes().is_empty(), "not asked");
    rig.attempts.parent.d2_confine_game = true;
    for (attempt, treatment) in [(3, Treatment::Off), (4, Treatment::On)] {
        tick(&mut rig, attempt, treatment, 1_000, true);
        assert!(record(&rig), "attempt {attempt}");
        assert_ne!(unit.mask(100), online);
        tick(&mut rig, attempt, treatment, 1_001, false);
        assert!(!record(&rig));
        assert_eq!(unit.mask(100), online);
    }
    // Two requests and two removals: nothing else was ever written.
    assert_eq!(unit.writes().len(), 4);
    // Both arms ran confined.
    assert!(rig.attempts.ran_confined(3) && rig.attempts.ran_confined(4));

    // A health stop mid-attempt lifts the restriction: that attempt did not run confined.
    tick(&mut rig, 6, Treatment::Off, 1_001, true);
    assert!(rig.attempts.ran_confined(6));
    rig.seen.lock().unwrap().health_blocked = true;
    tick(&mut rig, 6, Treatment::Off, 1_002, true);
    assert!(!rig.attempts.ran_confined(6) && rig.attempts.ran_confined(3));
    rig.seen.lock().unwrap().health_blocked = false;
    assert_eq!(unit.mask(100), online);

    tick(&mut rig, 5, Treatment::Off, 1_002, true);
    assert!(rig.attempts.pressure.diagnosis.abandon_confinement());
    assert_ne!(unit.mask(100), online);
    rig.attempts
        .tick_pressure(&study(DiagnosisCase::CleanIdle), 1_003, false);
    assert_eq!(unit.mask(100), online);
    assert!(!record(&rig));
}
