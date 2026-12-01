use super::*;
use crate::{
    autotune::research::oracle_cases::{CaseFile, evaluate, truths_digest},
    diagnosis::StutterCause,
    recorder::GpuSample,
};

fn gpu(busy: u32) -> Vec<GuardEvent> {
    (0..40)
        .map(|n| GuardEvent::Gpu {
            at: 1_000 + n,
            sample: GpuSample {
                gpu_busy_percent: Some(busy),
                ..Default::default()
            },
        })
        .collect()
}

fn saw(mut events: Vec<GuardEvent>, causes: &[StutterCause]) -> Vec<GuardEvent> {
    events.push(GuardEvent::Diagnosis {
        at: 1_100,
        causes: causes.to_vec(),
    });
    events
}

fn window(events: &[GuardEvent]) -> CaseWindow<'_> {
    CaseWindow {
        events,
        started_unix: 1_000,
        ended_unix: 1_300,
        lost_events: 0,
        truncated: false,
        evaluations: 60,
        candidates: 0,
    }
}

fn bare() -> CaseSetup {
    CaseSetup {
        attempt: 0,
        game_cpus: "0-7".into(),
        load: None,
        compile_units: None,
    }
}

fn loaded(cpu: u32) -> CaseSetup {
    let load =
        crate::autotune::research::pressure_control::pressure_evidence::competing_load_for_tests(
            cpu,
        );
    CaseSetup {
        attempt: 0,
        game_cpus: "0-7".into(),
        load: Some(load),
        compile_units: None,
    }
}

#[test]
fn the_cases_score_through_the_oracle_when_the_controller_is_right() {
    let quiet = gpu(40);
    let contended = saw(gpu(40), &[StutterCause::GameThreadSchedulerDelay]);
    let saturated = saw(gpu(99), &[StutterCause::GpuBoundCandidate]);
    let io = saw(gpu(40), &[StutterCause::BlockIoCandidate]);
    let rows = vec![
        row(DiagnosisCase::CleanIdle, &bare(), &window(&quiet)).unwrap(),
        row(DiagnosisCase::Contention, &loaded(2), &window(&contended)).unwrap(),
        row(DiagnosisCase::GpuSaturated, &bare(), &window(&saturated)).unwrap(),
        row(DiagnosisCase::BlockIo, &loaded(2), &window(&io)).unwrap(),
    ];
    assert!(rows[0].abstained);
    assert_eq!(rows[1].reported, ["runnable_delay"]);
    let truths: Vec<TruthRow> = CASES.iter().map(|case| case.truth_row()).collect();
    let evaluation = evaluate(&CaseFile {
        schema: 1,
        committed_unix: 900,
        truths_sha256: truths_digest(&truths),
        truths,
        diagnoses: rows,
    })
    .unwrap();
    assert_eq!((evaluation.positives, evaluation.included), (3, 3));
    assert!(evaluation.gate_passed, "{evaluation:?}");
}

#[test]
fn a_case_whose_condition_did_not_hold_gives_no_row() {
    let quiet = gpu(40);
    let why = |case, setup: &CaseSetup, w: &CaseWindow<'_>| row(case, setup, w).unwrap_err();
    assert_eq!(
        why(DiagnosisCase::GpuSaturated, &bare(), &window(&quiet)),
        "DiagnosisGpuNotSaturated"
    );
    assert_eq!(
        why(DiagnosisCase::Contention, &bare(), &window(&quiet)),
        "DiagnosisLoadMissing"
    );
    assert_eq!(
        why(DiagnosisCase::Contention, &loaded(12), &window(&quiet)),
        "DiagnosisLoadOnTheWrongCpus"
    );
    assert_eq!(
        why(DiagnosisCase::Separated, &loaded(2), &window(&quiet)),
        "DiagnosisLoadOnTheWrongCpus"
    );
    assert_eq!(
        why(DiagnosisCase::CleanIdle, &loaded(2), &window(&quiet)),
        "DiagnosisUnplannedLoad"
    );
    let long = CaseWindow {
        ended_unix: 9_000,
        ..window(&quiet)
    };
    assert_eq!(
        why(DiagnosisCase::Contention, &loaded(2), &long),
        "DiagnosisLoadMissedMostOfTheAttempt"
    );
    let unwatched = CaseWindow {
        evaluations: 0,
        ..window(&quiet)
    };
    assert_eq!(
        why(DiagnosisCase::CleanIdle, &bare(), &unwatched),
        "DiagnosisPlannerDidNotEvaluate"
    );
    let lossy = CaseWindow {
        lost_events: 1,
        ..window(&quiet)
    };
    assert_eq!(
        why(DiagnosisCase::CleanIdle, &bare(), &lossy),
        "DiagnosisWindowIncomplete"
    );
}

#[test]
fn a_proposed_action_is_not_an_abstention() {
    let quiet = gpu(40);
    let proposed = CaseWindow {
        candidates: 1,
        ..window(&quiet)
    };
    let row = row(DiagnosisCase::CleanIdle, &bare(), &proposed).unwrap();
    assert!(row.action_proposed && !row.abstained);
}

#[test]
fn a_compile_case_needs_a_finished_unit_and_competition_on_the_games_cpus() {
    let case = DiagnosisCase::Compile;
    assert_eq!(case.id(), "D3");
    assert_eq!(case.truth(), DiagnosisCase::Contention.truth());
    assert!(!CASES.contains(&case), "planned only with a named compiler");
    let events = gpu(40);
    let window = window(&events);
    let mut setup = loaded(3);
    assert_eq!(
        condition_held(case, &setup, &window),
        Err("DiagnosisCompileFinishedNothing")
    );
    setup.compile_units = Some(0);
    assert!(condition_held(case, &setup, &window).is_err());
    setup.compile_units = Some(4);
    assert_eq!(
        condition_held(case, &setup, &window),
        condition_held(DiagnosisCase::Contention, &setup, &window)
    );
}
