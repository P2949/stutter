use super::*;
use crate::autotune::research::scene_witness::{
    SceneContract, SceneEvent, SceneObservation, SceneProvider,
};

fn contract() -> SceneContract {
    SceneContract {
        provider: "fixture".into(),
        scene_sha256: "cd".repeat(32),
        route_markers: vec!["district".into(), "dock".into()],
        load_deadline_seconds: 120,
        max_silence_seconds: 60,
        max_progress_gap_seconds: 600,
    }
}

/// Reports what it is told to, one event per look, always about the process it is asked about.
struct Fixture {
    events: VecDeque<SceneEvent>,
    delay_first: bool,
    reported_ms: Option<u64>,
}

impl SceneProvider for Fixture {
    fn kind(&self) -> &str {
        "fixture"
    }
    fn observe(&mut self, process: SessionProcess, now_ms: u64) -> Vec<SceneObservation> {
        if std::mem::take(&mut self.delay_first) {
            return Vec::new();
        }
        let Some(event) = self.events.pop_front() else {
            return Vec::new();
        };
        let see = |at_ms, event| SceneObservation {
            at_ms,
            pid: process.pid,
            start_ticks: process.start_ticks,
            event,
        };
        // The heartbeats a witness sends between the things it has to report.
        let mut seen = Vec::new();
        while let Some(at) = self.reported_ms.filter(|at| now_ms > at + 50_000) {
            self.reported_ms = Some(at + 50_000);
            let scene_sha256 = contract().scene_sha256;
            seen.push(see(at + 50_000, SceneEvent::Present { scene_sha256 }));
        }
        self.reported_ms = Some(now_ms);
        seen.push(see(now_ms, event));
        seen
    }
}

fn loaded() -> SceneEvent {
    SceneEvent::Loaded {
        scene_sha256: contract().scene_sha256,
    }
}

fn marker(name: &str) -> SceneEvent {
    SceneEvent::Marker { name: name.into() }
}

fn scened_context() -> DispatchContextV1 {
    let mut context = context(true, true);
    context.intent.long_work_unit.as_mut().unwrap().scene = Some(contract());
    context
}

fn witnessed(
    events: Vec<SceneEvent>,
    states: Vec<LongProgress>,
) -> (
    LongAttemptHost<Inner, Scripted>,
    std::sync::Arc<std::sync::atomic::AtomicU64>,
) {
    let now = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let clock = now.clone();
    let host = host(states, false)
        .0
        .with_monotonic_clock(Box::new(move || {
            Some(clock.load(std::sync::atomic::Ordering::SeqCst))
        }))
        .with_scene(Box::new(Fixture {
            events: events.into(),
            delay_first: false,
            reported_ms: None,
        }));
    (host, now)
}

#[test]
fn a_unit_that_froze_a_scene_is_played_only_with_a_witness_of_that_kind() {
    let (mut bare, calls) = host(vec![], false);
    let refusal = bare.launch(&slot(), &scened_context()).unwrap_err();
    assert!(format!("{refusal:#}").contains("BlockedNoComparableLongWorkUnit"));
    assert_eq!(calls.lock().unwrap().launched, 0, "nothing is launched");
}

#[test]
fn a_witnessed_scene_goes_into_the_record_and_the_session_verifies() {
    let mut done = record(&"a".repeat(64));
    done.input = Some(crate::autotune::research::long_receipt::fixture_input(1));
    let (mut host, clock) = witnessed(
        vec![
            loaded(),
            marker("district"),
            marker("dock"),
            SceneEvent::Present {
                scene_sha256: contract().scene_sha256,
            },
        ],
        vec![
            LongProgress::Running,
            LongProgress::Running,
            LongProgress::Running,
            LongProgress::Completed(Box::new(done)),
        ],
    );
    host.launch(&slot(), &scened_context()).unwrap();
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(500_000, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(1_000_000, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(1_200_000, std::sync::atomic::Ordering::SeqCst);
    let Progress::Finished { evidence } = host.poll() else {
        panic!("a witnessed session finishes the attempt");
    };
    let scene = evidence
        .long_session
        .as_deref()
        .unwrap()
        .scene
        .as_ref()
        .unwrap();
    let reported = scene
        .observations
        .iter()
        .filter(|seen| !matches!(seen.event, SceneEvent::Present { .. }))
        .count();
    assert_eq!(reported, 3);
}

/// A clock that moves between two reads of one poll must not stamp an observation after the
/// time the driver was told the poll happened at.
#[test]
fn one_poll_stamps_its_observations_with_one_time() {
    let mut done = record(&"a".repeat(64));
    done.input = Some(crate::autotune::research::long_receipt::fixture_input(1));
    let (host, clock) = witnessed(
        vec![
            loaded(),
            marker("district"),
            marker("dock"),
            SceneEvent::Present {
                scene_sha256: contract().scene_sha256,
            },
        ],
        vec![
            LongProgress::Running,
            LongProgress::Running,
            LongProgress::Running,
            LongProgress::Completed(Box::new(done)),
        ],
    );
    let moving = clock.clone();
    let mut host = host.with_monotonic_clock(Box::new(move || {
        use std::sync::atomic::Ordering::SeqCst;
        // Still while the scene loads, so it is loaded before the route starts; moving at the end.
        let step = u64::from(moving.load(SeqCst) >= 1_200_000);
        Some(moving.fetch_add(step, SeqCst))
    }));
    host.launch(&slot(), &scened_context()).unwrap();
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(500_000, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(1_000_000, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(host.poll(), Progress::Running));
    clock.store(1_200_000, std::sync::atomic::Ordering::SeqCst);
    let outcome = host.poll();
    assert!(matches!(outcome, Progress::Finished { .. }), "{outcome:?}");
}

#[test]
fn a_scene_bound_route_starts_after_loading_is_confirmed() {
    let (bare, calls) = host(vec![], false);
    let mut clock_reads = 0u32;
    let mut host = bare
        .with_scene(Box::new(Fixture {
            events: vec![loaded()].into(),
            delay_first: true,
            reported_ms: None,
        }))
        .with_monotonic_clock(Box::new(move || {
            clock_reads += 1;
            Some(u64::from(clock_reads.saturating_sub(1)) * 10)
        }));
    host.launch(&slot(), &scened_context()).unwrap();

    assert!(matches!(host.poll(), Progress::Running));
    assert_eq!(calls.lock().unwrap().driver_processes, vec![None]);
    assert!(matches!(host.poll(), Progress::Running));
    let observed = calls.lock().unwrap().driver_processes.clone();
    assert_eq!(observed.len(), 2);
    assert_eq!(
        observed[0], None,
        "loading does not start route timing or input"
    );
    assert_eq!(
        observed[1].map(|process| (process.pid, process.start_ticks)),
        host.inner
            .target
            .map(|target| (target.pid, target.start_ticks)),
        "the exact attested process enters the route after scene confirmation"
    );
}

#[test]
fn a_scene_lost_or_changed_mid_session_stops_it_instead_of_measuring_something_else() {
    for (event, code) in [
        (SceneEvent::Lost, "LongSceneLost"),
        (
            SceneEvent::Changed {
                scene_sha256: "ee".repeat(32),
            },
            "LongSceneDrifted",
        ),
    ] {
        let (mut host, _) = witnessed(vec![loaded(), event], vec![]);
        host.launch(&slot(), &scened_context()).unwrap();
        assert!(matches!(host.poll(), Progress::Running));
        let Progress::Failed { code: got, .. } = host.poll() else {
            panic!("a departure fails the attempt");
        };
        assert_eq!(got, code);
    }
}

#[test]
fn more_observations_than_a_receipt_keeps_fail_the_attempt_instead_of_dropping_the_rest() {
    struct Flood;
    impl SceneProvider for Flood {
        fn kind(&self) -> &str {
            "fixture"
        }
        fn observe(&mut self, process: SessionProcess, now_ms: u64) -> Vec<SceneObservation> {
            (0..=crate::autotune::research::scene_witness::MAX_OBSERVATIONS)
                .map(|_| SceneObservation {
                    at_ms: now_ms,
                    pid: process.pid,
                    start_ticks: process.start_ticks,
                    event: SceneEvent::Lost,
                })
                .collect()
        }
    }
    let (mut host, _) = witnessed(vec![], vec![]);
    host.scene = Some(Box::new(Flood));
    host.launch(&slot(), &scened_context()).unwrap();
    let Progress::Failed { code, .. } = host.poll() else {
        panic!("an overflow fails the attempt");
    };
    assert_eq!(code, "LongSceneObservationsOverflow");
}

#[test]
fn a_session_whose_record_carries_no_witness_receipt_does_not_verify() {
    let (mut host, _) = witnessed(
        vec![],
        vec![LongProgress::Completed(Box::new(record(&"a".repeat(64))))],
    );
    host.launch(&slot(), &scened_context()).unwrap();
    // The provider saw nothing: the receipt it leaves is empty and the verifier refuses it.
    let Progress::Failed { code, .. } = host.poll() else {
        panic!("an unwitnessed session fails");
    };
    assert_eq!(code, "LongSceneNeverWitnessed");
}

#[test]
fn nothing_is_admitted_before_the_scene_is_confirmed_and_nothing_after_it_is_lost() {
    let (mut host, _) = witnessed(vec![loaded(), marker("district"), SceneEvent::Lost], vec![]);
    assert!(
        host.scene_admits(),
        "no unit in flight: the inner host decides"
    );
    host.launch(&slot(), &scened_context()).unwrap();
    assert!(!host.scene_admits(), "launched, not yet seen");
    host.poll();
    assert!(host.scene_admits(), "loaded");
    host.poll();
    assert!(host.scene_admits(), "the expected marker retains admission");
    host.poll();
    assert!(!host.scene_admits(), "lost");
}
#[test]
fn a_bad_first_observation_never_opens_admission() {
    for event in [
        marker("district"),
        SceneEvent::Loaded {
            scene_sha256: "ee".repeat(32),
        },
    ] {
        let (mut host, _) = witnessed(vec![event, loaded()], vec![]);
        host.launch(&slot(), &scened_context()).unwrap();
        assert!(matches!(host.poll(), Progress::Failed { .. }));
        assert!(!host.scene_admits());
    }
}
