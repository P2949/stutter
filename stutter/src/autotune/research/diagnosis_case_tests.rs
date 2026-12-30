use super::*;
use crate::{
    autotune::research::oracle_cases::{CaseFile, evaluate, truths_digest},
    diagnosis::StutterCause,
    metrics::{LatencyHistogram, LatencyHistogramBucket},
    recorder::{BlockIoRecord, GpuSample},
};

fn gpu(busy: u32) -> Vec<GuardEvent> {
    (0..40)
        .map(|n| GuardEvent::Gpu {
            at: 1_000 + n,
            origin: None,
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
        basis: vec!["anchor Game game".to_owned()],
    });
    events
}

fn with_io(mut events: Vec<GuardEvent>) -> Vec<GuardEvent> {
    events.push(GuardEvent::BlockIo {
        at: 1_050,
        event: BlockIoRecord {
            elapsed_ms: 1,
            tid: 7.into(),
            correlation_basis: "dev-sector".into(),
            dev: 1,
            nr_sector: 8,
            sector: 9,
            duration_ns: 5_000_000,
            timestamp_ns: 10,
            rwbs: "W".to_owned(),
        },
    });
    events
}

/// 2,000 runnable events, all of `latency_ns`.
fn population(latency_ns: u64) -> Vec<LatencyHistogramBucket> {
    let mut histogram = LatencyHistogram::new();
    for _ in 0..2_000 {
        histogram.record(latency_ns);
    }
    histogram.snapshot()
}

struct Attempt {
    events: Vec<GuardEvent>,
    histogram: Vec<LatencyHistogramBucket>,
    max_ns: u64,
}

fn attempt(events: Vec<GuardEvent>, latency_ns: u64) -> Attempt {
    Attempt {
        events,
        histogram: population(latency_ns),
        max_ns: latency_ns,
    }
}

const QUIET_NS: u64 = 100_000;
const PRESSURED_NS: u64 = 8_000_000;

fn quiet() -> Attempt {
    attempt(gpu(40), QUIET_NS)
}

fn window(attempt: &Attempt) -> CaseWindow<'_> {
    CaseWindow {
        events: &attempt.events,
        histogram: &attempt.histogram,
        max_ns: attempt.max_ns,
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
        attempt: 1,
        game_cpus: "0-7".into(),
        confined_from: None,
        arms_matched: false,
        d2_exposure: Vec::new(),
        d2_observations_complete: false,
        load: None,
        compile_units: None,
        shared_device: None,
        blocked: None,
        topology: None,
    }
}

fn loaded(cpu: u32) -> CaseSetup {
    let load =
        crate::autotune::research::pressure_control::pressure_evidence::competing_load_for_tests(
            cpu,
        );
    CaseSetup {
        load: Some(load),
        shared_device: Some(true),
        ..bare()
    }
}

fn d2_setup() -> CaseSetup {
    use super::{CaseTopology, D2ExposureSample};
    let topology = CaseTopology {
        online: "0-15".into(),
        cores: (0..16)
            .map(|cpu| format!("{},{}", cpu / 2 * 2, cpu / 2 * 2 + 1))
            .collect(),
    };
    let d2_exposure = (1_000u64..=1_300)
        .step_by(20)
        .map(|unix| D2ExposureSample {
            unix,
            monotonic_ms: unix * 1_000,
            game_cpus: "0-7".into(),
            tree_generation: "stable-tree".into(),
            topology_generation: "stable-topology".into(),
        })
        .collect();
    CaseSetup {
        load: loaded(9).load,
        d2_exposure,
        d2_observations_complete: true,
        topology: Some(topology),
        ..bare()
    }
}

fn judged(
    case: DiagnosisCase,
    setup: &CaseSetup,
    off: &Attempt,
    on: &Attempt,
) -> Result<DiagnosisRow, &'static str> {
    row(case, setup, &window(off), &window(on))
}

#[test]
fn the_cases_score_through_the_oracle_when_the_controller_is_right() {
    let contended = attempt(
        saw(gpu(40), &[StutterCause::GameThreadSchedulerDelay]),
        PRESSURED_NS,
    );
    let saturated = attempt(saw(gpu(99), &[StutterCause::GpuBoundCandidate]), QUIET_NS);
    let io = attempt(
        with_io(saw(gpu(40), &[StutterCause::BlockIoCandidate])),
        QUIET_NS,
    );
    let rows = vec![
        judged(DiagnosisCase::CleanIdle, &bare(), &quiet(), &quiet()).unwrap(),
        judged(DiagnosisCase::Contention, &loaded(2), &quiet(), &contended).unwrap(),
        judged(DiagnosisCase::Separated, &d2_setup(), &quiet(), &quiet()).unwrap(),
        judged(DiagnosisCase::GpuSaturated, &bare(), &quiet(), &saturated).unwrap(),
        judged(DiagnosisCase::BlockIo, &loaded(2), &quiet(), &io).unwrap(),
        judged(
            DiagnosisCase::Compile,
            &CaseSetup {
                compile_units: Some(4),
                ..loaded(2)
            },
            &quiet(),
            &contended,
        )
        .unwrap(),
    ];
    assert!(rows[0].abstained);
    assert_eq!(rows[1].reported, ["runnable_delay"]);
    let truths: Vec<TruthRow> = CASES
        .iter()
        .chain([&DiagnosisCase::Compile])
        .map(|case| case.truth_row())
        .collect();
    let evaluation = evaluate(&CaseFile {
        schema: 1,
        committed_unix: 900,
        truths_sha256: truths_digest(&truths),
        truths,
        diagnoses: rows,
    })
    .unwrap();
    assert_eq!((evaluation.positives, evaluation.included), (4, 4));
    assert!(evaluation.gate_passed, "{evaluation:?}");
}

/// Starting a load is exposure: the truth stands only where the matched populations show it.
#[test]
fn what_the_attempts_measured_decides_whether_a_case_can_be_scored() {
    let pressured = || attempt(gpu(40), PRESSURED_NS);
    let sparse = Attempt {
        histogram: LatencyHistogram::new().snapshot(),
        ..quiet()
    };
    let why = |case, setup: &CaseSetup, off: &Attempt, on: &Attempt| {
        judged(case, setup, off, on).unwrap_err()
    };
    use DiagnosisCase::{BlockIo, CleanIdle, Contention, GpuSaturated};
    // The load ran and made nobody wait, or the game already waited without it.
    assert_eq!(
        why(Contention, &loaded(2), &quiet(), &quiet()),
        "DiagnosisNoRunnableContrast"
    );
    assert_eq!(
        why(Contention, &loaded(2), &pressured(), &pressured()),
        "DiagnosisNoRunnableContrast"
    );
    // Nothing injected, yet one attempt was not quiet; or too few events to say.
    assert_eq!(
        why(CleanIdle, &bare(), &pressured(), &quiet()),
        "DiagnosisNotQuiet"
    );
    assert_eq!(
        why(CleanIdle, &bare(), &quiet(), &sparse),
        "DiagnosisPressureUnknown"
    );
    // A saturated GPU beside real runnable pressure cannot grade a CPU cause false.
    assert_eq!(
        why(
            GpuSaturated,
            &bare(),
            &quiet(),
            &attempt(gpu(99), PRESSURED_NS)
        ),
        "DiagnosisRunnablePressureBesideTheGpu"
    );
    assert_eq!(
        why(GpuSaturated, &bare(), &quiet(), &quiet()),
        "DiagnosisGpuNotSaturated"
    );
    // Bytes written alone show nothing: the device must be shared and the overlaps must appear with the writer.
    let io = attempt(with_io(gpu(40)), QUIET_NS);
    let elsewhere = CaseSetup {
        shared_device: Some(false),
        ..loaded(2)
    };
    assert_eq!(
        why(BlockIo, &elsewhere, &quiet(), &io),
        "DiagnosisIoDeviceNotShared"
    );
    assert_eq!(why(BlockIo, &loaded(2), &io, &io), "DiagnosisNoIoContrast");
    assert_eq!(
        why(BlockIo, &loaded(2), &quiet(), &quiet()),
        "DiagnosisNoIoContrast"
    );
    let blocked = CaseSetup {
        blocked: Some("BlockedNoSeparateCores".into()),
        topology: None,
        ..bare()
    };
    assert_eq!(
        why(DiagnosisCase::Separated, &blocked, &quiet(), &quiet()),
        "DiagnosisBlockedByTheHost"
    );
}

#[test]
fn a_case_whose_condition_did_not_hold_gives_no_row() {
    let quiet = quiet();
    let why = |case, setup: &CaseSetup, on: &CaseWindow<'_>| {
        row(case, setup, &window(&quiet), on).unwrap_err()
    };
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
fn separated_diagnosis_requires_continuous_stable_tree_topology_and_worker_separation() {
    let held = d2_setup();
    assert!(condition_held(DiagnosisCase::Separated, &held, &window(&quiet())).is_ok());

    let mut changed_tree = held.clone();
    changed_tree.d2_exposure[5].tree_generation = "replacement-thread".into();
    assert_eq!(
        condition_held(DiagnosisCase::Separated, &changed_tree, &window(&quiet())),
        Err("DiagnosisD2ExposureChanged")
    );

    let mut changed_topology = held.clone();
    changed_topology.d2_exposure[5].topology_generation = "changed-topology".into();
    assert_eq!(
        condition_held(
            DiagnosisCase::Separated,
            &changed_topology,
            &window(&quiet())
        ),
        Err("DiagnosisD2ExposureChanged")
    );

    let mut gapped = held.clone();
    gapped.d2_exposure[5].unix += 31;
    assert_eq!(
        condition_held(DiagnosisCase::Separated, &gapped, &window(&quiet())),
        Err("DiagnosisD2ExposureIncomplete")
    );

    let mut shortened = held;
    shortened.d2_exposure.pop();
    assert_eq!(
        condition_held(DiagnosisCase::Separated, &shortened, &window(&quiet())),
        Err("DiagnosisD2ExposureIncomplete")
    );

    let mut unreadable = d2_setup();
    unreadable.d2_observations_complete = false;
    assert_eq!(
        condition_held(DiagnosisCase::Separated, &unreadable, &window(&quiet())),
        Err("DiagnosisD2ExposureIncomplete")
    );

    let mut sibling = d2_setup();
    sibling.game_cpus = "0,2,4,6".into();
    for sample in &mut sibling.d2_exposure {
        sample.game_cpus = sibling.game_cpus.clone();
    }
    sibling.load = loaded(1).load;
    assert_eq!(
        condition_held(DiagnosisCase::Separated, &sibling, &window(&quiet())),
        Err("DiagnosisLoadOnTheWrongCpus")
    );
}

#[test]
fn a_proposed_action_is_not_an_abstention() {
    let quiet = quiet();
    let proposed = CaseWindow {
        candidates: 1,
        ..window(&quiet)
    };
    let row = row(
        DiagnosisCase::CleanIdle,
        &bare(),
        &window(&quiet),
        &proposed,
    )
    .unwrap();
    assert!(row.action_proposed && !row.abstained);
}

#[test]
fn a_compile_case_needs_a_finished_unit_and_competition_on_the_games_cpus() {
    let case = DiagnosisCase::Compile;
    assert_eq!(case.id(), "D3");
    assert_eq!(case.truth(), DiagnosisCase::Contention.truth());
    assert!(!CASES.contains(&case), "planned only with a named compiler");
    let quiet = quiet();
    let window = window(&quiet);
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

/// The host's ruling out of the separated control stands only if the raw topology bears it out.
#[test]
fn a_ruling_out_is_recomputed_from_the_topology_it_names() {
    use super::{CaseSetup, CaseTopology};
    let ruled = |game: &str, online: &str, cores: &[&str]| CaseSetup {
        game_cpus: game.into(),
        confined_from: None,
        blocked: Some("BlockedNoSeparateCores".into()),
        topology: Some(CaseTopology {
            online: online.into(),
            cores: cores.iter().map(|core| (*core).to_owned()).collect(),
        }),
        ..bare()
    };
    // Four threads on two cores, the game on all of them: no core of its own to separate onto.
    assert!(ruled("0-3", "0-3", &["0,1", "0,1", "2,3", "2,3"]).leaves_no_separate_core());
    // The game on one core only: the other is free, so the ruling out is false.
    assert!(!ruled("0-1", "0-3", &["0,1", "0,1", "2,3", "2,3"]).leaves_no_separate_core());
    // CPUs 2 and 3 have no readable core: a core that cannot be read is not known to be separate, so the ruling stands.
    assert!(ruled("0-1", "0-3", &["0,1", "0,1"]).leaves_no_separate_core());
    // No topology, or none for the game's CPUs: nothing to recompute from.
    assert!(
        !CaseSetup {
            blocked: Some("BlockedNoSeparateCores".into()),
            ..bare()
        }
        .leaves_no_separate_core()
    );
    assert!(!ruled("", "0-3", &["0,1"]).leaves_no_separate_core());
}

/// A definite claim the oracle has no name for, made about a clean idle game, is a false positive and is kept.
#[test]
fn an_irq_claimed_on_the_clean_idle_case_is_kept_and_scored_as_a_false_positive() {
    let irq = attempt(saw(gpu(40), &[StutterCause::IrqDelayCandidate]), QUIET_NS);
    let row = judged(DiagnosisCase::CleanIdle, &bare(), &quiet(), &irq).unwrap();
    assert!(!row.abstained && row.reported.is_empty(), "{row:?}");
    assert_eq!(row.unmapped, ["IrqDelayCandidate"]);
    let truths = vec![DiagnosisCase::CleanIdle.truth_row()];
    let evaluation = evaluate(&CaseFile {
        schema: 1,
        committed_unix: 900,
        truths_sha256: truths_digest(&truths),
        truths,
        diagnoses: vec![row],
    })
    .unwrap();
    assert_eq!(
        (
            evaluation.false_positive_cases,
            evaluation.correct_abstentions
        ),
        (1, 0),
        "{evaluation:?}"
    );
}

/// A52-01: a D2 case whose control attempt did not run confined as the treated one did compares nothing.
#[test]
fn a_confined_separated_case_needs_both_arms_confined() {
    let confined = |arms_matched| CaseSetup {
        confined_from: Some("0-15".into()),
        arms_matched,
        ..d2_setup()
    };
    let judge = |setup: &CaseSetup| judged(DiagnosisCase::Separated, setup, &quiet(), &quiet());
    assert!(judge(&confined(true)).is_ok());
    assert_eq!(
        judge(&confined(false)).err(),
        Some("DiagnosisD2ArmsUnmatched")
    );
}
