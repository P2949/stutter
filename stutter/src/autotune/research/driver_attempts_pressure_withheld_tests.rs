use super::*;

/// A platform that withholds owned CPU pressure starts no load and stops a running one (A47-01), through the same
/// production tick that starts it; the load is not a classifier field a caller may forget to consult.
#[test]
fn a_withheld_platform_never_starts_the_load_and_stops_a_running_one() {
    let loaded = |rig: &mut Rig, now: u64| {
        rig.seen.lock().unwrap().treatment = Some(Treatment::On);
        let study = rig.study.clone();
        rig.attempts.tick_pressure(&study, now, true);
        rig.attempts.pressure_loading()
    };
    // Withheld from the start: the load never begins, however long the attempt runs.
    let mut never = rig();
    never.seen.lock().unwrap().withheld = true;
    for now in [1_000, 1_060, 1_500] {
        assert!(!loaded(&mut never, now));
    }
    // Running, then a fault appears in the platform evidence: the load stops at once.
    let mut running = rig();
    assert!(!loaded(&mut running, 1_000), "baseline first");
    assert!(loaded(&mut running, 1_060));
    running.seen.lock().unwrap().withheld = true;
    assert!(!loaded(&mut running, 1_061));
    // Once the platform no longer withholds, the same study may load again in a fresh attempt.
    running.seen.lock().unwrap().withheld = false;
    assert!(!loaded(&mut running, 1_062) || loaded(&mut running, 1_130));
}

/// A health stop or a withheld platform ends a diagnosis case's load for that attempt: the next tick must not take the
/// same attempt for a new one and load it again with a fresh time budget (PLAN Q-08).
#[test]
fn an_interrupted_diagnosis_load_does_not_start_again_in_the_same_attempt() {
    use crate::autotune::research::oracle_cases::diagnosis_case::DiagnosisCase;
    let study = plan(&parent())
        .unwrap()
        .into_iter()
        .find(|study| study.stage == Stage::Diagnosis(DiagnosisCase::Contention))
        .unwrap();
    for interrupt in [
        |seen: &mut Seen, on: bool| seen.health_blocked = on,
        |seen: &mut Seen, on: bool| seen.withheld = on,
        |seen: &mut Seen, on: bool| {
            seen.treatment = Some(if on { Treatment::Off } else { Treatment::On })
        },
    ] {
        let mut rig = rig();
        let loading = |rig: &mut Rig, now: u64| {
            rig.attempts.tick_pressure(&study, now, true);
            rig.attempts.pressure.diagnosis_loading()
        };
        rig.seen.lock().unwrap().treatment = Some(Treatment::On);
        assert!(loading(&mut rig, 1_000));
        interrupt(&mut rig.seen.lock().unwrap(), true);
        assert!(!loading(&mut rig, 1_001));
        interrupt(&mut rig.seen.lock().unwrap(), false);
        assert!(!loading(&mut rig, 1_002), "the same attempt loaded twice");
        // Another attempt is its own.
        rig.seen.lock().unwrap().index = Some(3);
        assert!(loading(&mut rig, 1_100));
    }
}

/// The resident window ends when its attempt stops running, so a later attempt's arrival or the study's freeze cannot
/// stretch it past what the loads and the exposure samples covered.
#[test]
fn a_resident_window_ends_with_its_attempt() {
    use crate::autotune::research::{driver::Step, resident_observer::ResidentObserver};
    let observer = Arc::new(Mutex::new(ResidentObserver::default()));
    let mut rig = rig();
    rig.attempts = rig.attempts.with_resident(observer.clone());
    rig.attempts.follow_resident(&Step::Running(1), 1_000);
    rig.attempts.follow_resident(&Step::Waiting, 1_030);
    assert!(observer.lock().unwrap().finished().is_empty(), "still open");
    rig.attempts
        .follow_resident(&Step::SettlementPending, 1_060);
    let observer = observer.lock().unwrap();
    assert_eq!(observer.finished().len(), 1);
    assert_eq!(observer.finished()[0].ended_unix, 1_060);
}
