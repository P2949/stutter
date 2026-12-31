use std::{collections::BTreeSet, os::unix::fs::PermissionsExt};

use super::*;
use crate::autotune::research::report_store::write_new;

fn row(slot: u32, try_number: u32, treatment: Treatment, units: u64) -> AttemptWork {
    AttemptWork {
        slot,
        try_number,
        treatment,
        units,
        seconds: 100,
        load_seconds: Some(100),
        early_exit: false,
        started_unix: None,
        target: None,
        progress: Vec::new(),
        progress_valid: false,
        refused: None,
    }
}

#[test]
fn whole_load_rate_excludes_time_after_the_load_ended() {
    let early = AttemptWork {
        load_seconds: Some(40),
        early_exit: true,
        ..row(0, 0, Treatment::Off, 20)
    };
    let said = describe_rows(
        std::slice::from_ref(&early),
        &BTreeSet::from([(0, 0)]),
        &[],
        None,
    );
    assert_eq!(said["units_per_second_off"], 0.5);
    assert_eq!(said["early_exits"], 1);
    assert_eq!(said["attempt_seconds"], 100);
    assert!(said["exposure_units_per_second_off"].is_null());
    let old = AttemptWork {
        load_seconds: None,
        ..early
    };
    let said = describe_rows(&[old], &BTreeSet::from([(0, 0)]), &[], None);
    assert!(said["units_per_second_off"].is_null());
}

#[test]
fn only_a_journalled_success_is_rated_even_if_the_last_try_has_work() {
    use crate::autotune::research::{
        ProtonSource, ResearchTool,
        driver::build_schedule,
        driver_failure::FailureClass,
        journal::{AttemptOutcome, AttemptRecord, ResearchJournal},
    };
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    let journal_path = root.path().join("journal");
    std::fs::create_dir(&journal_path).unwrap();
    std::fs::set_permissions(&journal_path, std::fs::Permissions::from_mode(0o700)).unwrap();
    let uid = crate::syscall::geteuid();
    let mut intent = crate::autotune::research::tests::intent();
    intent.uid = uid;
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.compile_case = Some(
        crate::autotune::research::oracle_cases::diagnosis_case::compile_load::CompileCase {
            compiler: "/nonexistent/c++".into(),
            compiler_sha256: "c".repeat(64),
            max_throughput_loss_percent: 25,
        },
    );
    write_new(&dir, "intent.json", &serde_json::to_vec(&intent).unwrap()).unwrap();
    let mut journal = ResearchJournal::open(
        File::open(journal_path).unwrap().into(),
        uid,
        build_schedule(&intent).unwrap(),
    )
    .unwrap();
    let first = journal.start().unwrap();
    journal
        .seal_try(AttemptRecord {
            slot: first,
            outcome: AttemptOutcome::ClassifiedFailure {
                class: FailureClass::Interrupted,
                code: "EnvironmentInterrupted".into(),
            },
        })
        .unwrap();
    let success = journal.start().unwrap();
    journal
        .seal(AttemptRecord {
            slot: success,
            outcome: AttemptOutcome::Completed {
                evidence_sha256: "d".repeat(64),
            },
        })
        .unwrap();
    let failed = journal.start().unwrap();
    journal
        .seal(AttemptRecord {
            slot: failed,
            outcome: AttemptOutcome::Failed {
                code: "FixtureFailure".into(),
            },
        })
        .unwrap();
    drop(journal);
    write_new(
        &dir,
        FILE,
        &serde_json::to_vec(&[
            row(0, 0, Treatment::Off, 900),
            row(0, 1, Treatment::Off, 10),
            row(1, 0, Treatment::Off, 500),
        ])
        .unwrap(),
    )
    .unwrap();
    let said = described(&dir, uid);
    assert_eq!(said["units_per_second_off"], 0.1);
    assert_eq!(said["attempts"], 1);
    assert_eq!(said["failed_tries"], 2);
}

#[test]
fn overlap_alone_never_produces_an_exposure_rate() {
    let receipts = [serde_json::json!({
        "pid": 7, "start_ticks": 70, "applied_unix": 1_020, "settled_unix": 1_080,
        "measure_from_unix": 1_020, "measure_until_unix": 1_080
    })];
    let treated = AttemptWork {
        started_unix: Some(1_000),
        target: Some((7, 70)),
        ..row(1, 0, Treatment::On, 30)
    };
    let completed = BTreeSet::from([(1, 0)]);
    let said = describe_rows(std::slice::from_ref(&treated), &completed, &receipts, None);
    assert_eq!(said["units_per_second_on"], 0.3);
    assert_eq!(said["exposure_overlap_seconds"], 60);
    assert!(said["exposure_units_per_second_on"].is_null());
    let other = AttemptWork {
        target: Some((8, 80)),
        ..treated
    };
    let said = describe_rows(&[other], &completed, &receipts, None);
    assert_eq!(said["exposure_overlap_seconds"], 0);
    assert_eq!(said["treated_attempts_without_exposure"], 1);
    assert_eq!(said["safety_threshold"], COMPILE_THRESHOLD);
    assert!(said["verdict"].is_null());
}

#[test]
fn exposure_progress_uses_only_complete_nonuniform_intervals_inside_the_window() {
    let samples = [
        ProgressSample {
            at_unix: 0,
            units: 0,
        },
        ProgressSample {
            at_unix: 10,
            units: 1,
        },
        ProgressSample {
            at_unix: 20,
            units: 4,
        },
        ProgressSample {
            at_unix: 30,
            units: 4,
        },
        ProgressSample {
            at_unix: 40,
            units: 10,
        },
    ];
    assert_eq!(progress_inside(&samples, true, 15, 35), Some((0, 10)));
    assert_eq!(progress_inside(&samples, true, 10, 30), Some((3, 20)));
    assert_eq!(progress_inside(&samples, false, 10, 30), None);
    assert_eq!(progress_inside(&samples[..1], true, 10, 30), None);
}

#[test]
fn progress_sampling_replaces_same_second_and_rejects_reversed_or_overbound_history() {
    let mut samples = Vec::new();
    let mut valid = true;
    observe_progress(&mut samples, &mut valid, 10, 1);
    observe_progress(&mut samples, &mut valid, 10, 2);
    assert_eq!(
        samples,
        [ProgressSample {
            at_unix: 10,
            units: 2
        }]
    );
    observe_progress(&mut samples, &mut valid, 9, 3);
    assert!(!valid);
    let mut bounded: Vec<ProgressSample> = (0..MAX_PROGRESS_SAMPLES as u64)
        .map(|index| ProgressSample {
            at_unix: index * 2 * PROGRESS_SPACING_SECONDS,
            units: 0,
        })
        .collect();
    let mut valid = true;
    let later = bounded.last().unwrap().at_unix + 2 * PROGRESS_SPACING_SECONDS;
    observe_progress(&mut bounded, &mut valid, later, 1);
    assert!(!valid);
}

/// A52-03 review: an hour of observations every second overran the record's bound.
#[test]
fn an_hour_watched_every_second_keeps_a_small_history_ending_at_the_last_look() {
    let (mut samples, mut valid) = (Vec::new(), true);
    for now in 0..COMPILE_MAX_SECONDS {
        observe_progress(&mut samples, &mut valid, now, now / 7);
    }
    assert!(valid);
    assert!(samples.len() < MAX_PROGRESS_SAMPLES);
    assert_eq!(samples.last().unwrap().at_unix, COMPILE_MAX_SECONDS - 1);
    assert!(
        samples
            .windows(2)
            .all(|pair| pair[1].at_unix - pair[0].at_unix <= PROGRESS_SPACING_SECONDS)
    );
    let rows = vec![row(0, 0, Treatment::On, 1); 32]
        .into_iter()
        .map(|mut row| {
            row.progress = samples.clone();
            row
        })
        .collect::<Vec<_>>();
    assert!((serde_json::to_vec(&rows).unwrap().len() as u64) < MAX_RECORD_BYTES);
}

#[test]
fn existing_outside_work_record_is_accepted_only_when_identical() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = File::open(root.path()).unwrap();
    let uid = crate::syscall::geteuid();
    write_once(&dir, uid, b"first").unwrap();
    write_once(&dir, uid, b"first").unwrap();
    assert!(write_once(&dir, uid, b"changed").is_err());
}

#[test]
fn matched_on_and_off_rates_use_only_successful_attempt_progress_inside_their_windows() {
    let progress = (0..=10)
        .map(|index| ProgressSample {
            at_unix: 100 + index * 10,
            units: index * 2,
        })
        .collect::<Vec<_>>();
    let mut off = row(0, 0, Treatment::Off, 10);
    off.started_unix = Some(100);
    off.target = Some((8, 80));
    off.progress = progress.clone();
    off.progress_valid = true;
    let mut on = row(1, 0, Treatment::On, 10);
    on.started_unix = Some(100);
    on.target = Some((7, 70));
    on.progress = progress;
    on.progress_valid = true;
    let rows = [off, on];
    let complete = BTreeSet::from([(0, 0), (1, 0)]);
    let receipts = [serde_json::json!({
        "pid": 7, "start_ticks": 70, "applied_unix": 110, "settled_unix": 190,
        "measure_from_unix": 110, "measure_until_unix": 190
    })];
    let window = serde_json::json!({
        "start_unix": 110, "end_unix": 190, "lost": 0, "same_target": true,
        "histogram": [], "max_ns": 0, "foreground_p99_ms": 1.0,
        "foreground_samples": 1, "foreground_over_5ms": 0,
        "thermal_degraded": false, "thermal_throttle_count": 0,
        "cpu_power_limited": false, "gpu_power_limited": false
    });
    let latency: crate::autotune::research::action_latency::LatencyRecord =
        serde_json::from_value(serde_json::json!({
            "schema": 1, "metric": "fixture", "pairs": [{
                "off_slot": 0, "on_slot": 1,
                "off_process": {"pid": 8, "start_ticks": 80, "uid": 1000},
                "on_process": {"pid": 7, "start_ticks": 70, "uid": 1000},
                "off": window, "on": window
            }]
        }))
        .unwrap();
    let said = describe_rows(&rows, &complete, &receipts, Some(&latency));
    assert_eq!(said["exposure_units_per_second_off"], 0.2);
    assert_eq!(said["exposure_units_per_second_on"], 0.2);
    assert_eq!(said["verdict"], "Within");

    // A quarter slower is still allowed; more than that starved the compile.
    assert_eq!(compile_verdict(Some(1.0), Some(0.75)), Some("Within"));
    assert_eq!(compile_verdict(Some(1.0), Some(0.74)), Some("Starved"));
    assert_eq!(compile_verdict(Some(0.0), Some(1.0)), None);
    assert_eq!(compile_verdict(Some(1.0), None), None);

    let mut incomplete = rows.clone();
    incomplete[0].progress_valid = false;
    let said = describe_rows(&incomplete, &complete, &receipts, Some(&latency));
    assert!(said["exposure_units_per_second_off"].is_null());
    assert_eq!(said["exposure_units_per_second_on"], 0.2);
}

/// A52-03: an attempt of twenty minutes watched once a second beside a load bounded at five: the history stops when
/// the load does, and stays usable.
#[test]
fn a_long_attempt_stops_sampling_when_the_load_ends_and_keeps_its_history() {
    const BOUND: u64 = 300;
    let (mut progress, mut valid, mut ended) = (Vec::new(), true, None);
    for now in 0..1_200u64 {
        let units = now.min(BOUND);
        sample(
            &mut progress,
            &mut valid,
            &mut ended,
            now,
            units,
            now < BOUND,
        );
    }
    assert!(valid);
    assert_eq!(ended, Some(BOUND));
    assert_eq!(progress.last().unwrap().at_unix, BOUND);
}

/// A52-03 review: a compile that died during the held stretch read as within, its rate up to then being unchanged.
#[test]
fn a_compile_that_died_is_never_within() {
    assert!(died(false, 40, 900));
    assert!(!died(false, 898, 900), "its own deadline");
    assert!(!died(true, 40, 900));

    let rows = [
        AttemptWork {
            early_exit: true,
            load_seconds: Some(40),
            ..row(0, 0, Treatment::On, 20)
        },
        row(1, 0, Treatment::Off, 50),
    ];
    let said = describe_rows(&rows, &BTreeSet::from([(0, 0), (1, 0)]), &[], None);
    assert_eq!(said["state"], "Failed");
    assert!(said["verdict"].is_null());
    assert!(STATES.contains(&"Failed"));
}

/// A52-03: a compile that was named and did not run, did not finish, or was not watched is said to be that.
#[test]
fn a_named_compile_that_is_not_there_is_never_read_as_none_named() {
    let completed = BTreeSet::from([(0, 0), (1, 0)]);
    let told = |rows: &[AttemptWork]| describe_rows(rows, &completed, &[], None)["state"].clone();
    let off = row(0, 0, Treatment::Off, 10);
    let on = row(1, 0, Treatment::On, 10);
    assert_eq!(told(&[]), "Incomplete");
    assert_eq!(told(std::slice::from_ref(&off)), "Incomplete");
    assert_eq!(
        told(&[off.clone(), on.clone()]),
        "Incomplete",
        "nothing held"
    );
    assert_eq!(
        told(&[off.clone(), off.clone()]),
        "Corrupt",
        "one try twice"
    );
    let refused = AttemptWork {
        refused: Some("NoCgroup".to_owned()),
        load_seconds: None,
        ..on
    };
    assert_eq!(told(&[off, refused]), "Refused");
    assert_eq!(
        described(&empty_dir(), crate::syscall::geteuid())["state"],
        "Unknown"
    );
}

fn empty_dir() -> File {
    let dir = tempfile::tempdir().unwrap();
    File::open(dir.path()).unwrap()
}
