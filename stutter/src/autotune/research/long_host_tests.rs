use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use super::*;
use crate::autotune::research::long_receipt::{
    LongSessionRecord, Phase, SessionProcess, UnavailableDriver,
};

#[derive(Default)]
struct Calls {
    launched: u32,
    inner_aborts: u32,
    driver_aborts: u32,
    /// The session's own teardown cannot be proven.
    retire_fails: bool,
    driver_processes: Vec<Option<SessionProcess>>,
}

struct Inner {
    calls: Arc<Mutex<Calls>>,
    witness: Option<crate::autotune::research::loaded_runtime::RuntimeWitness>,
    poll: Option<Progress>,
    abort_fails: bool,
    steps: VecDeque<crate::autotune::research::steam_host::StopStep>,
    target: Option<ChildTarget>,
}

impl AttemptHost for Inner {
    fn game_process(&mut self) -> Option<ChildTarget> {
        self.target
    }
    fn runtime_witness(
        &mut self,
    ) -> Option<crate::autotune::research::loaded_runtime::RuntimeWitness> {
        self.witness.clone()
    }
    fn safe_window(&mut self) -> bool {
        true
    }
    fn arm_spec(&mut self, _: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        unreachable!("not armed in these tests")
    }
    fn attempt_index(&mut self) -> Option<u32> {
        Some(0)
    }
    fn launch(&mut self, _: &AttemptSlot, _: &DispatchContextV1) -> anyhow::Result<()> {
        self.calls.lock().unwrap().launched += 1;
        Ok(())
    }
    fn poll(&mut self) -> Progress {
        self.poll.take().unwrap_or(Progress::Running)
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        self.calls.lock().unwrap().inner_aborts += 1;
        anyhow::ensure!(!self.abort_fails, "unsettled");
        Ok(())
    }
    fn abort_step(&mut self) -> crate::autotune::research::steam_host::StopStep {
        if let Some(step) = self.steps.pop_front() {
            return step;
        }
        if self.abort().is_ok() {
            crate::autotune::research::steam_host::StopStep::Settled
        } else {
            crate::autotune::research::steam_host::StopStep::Unsettled
        }
    }
}

struct Scripted {
    calls: Arc<Mutex<Calls>>,
    states: VecDeque<LongProgress>,
}

impl LongSessionDriver for Scripted {
    fn retire(&mut self) -> Result<(), &'static str> {
        if self.calls.lock().unwrap().retire_fails {
            Err("LongSessionTeardownUnproven")
        } else {
            Ok(())
        }
    }
    fn check(&mut self, _: &LongWorkUnit) -> Result<(), &'static str> {
        Ok(())
    }
    fn start(&mut self, _: &LongWorkUnit) -> Result<(), &'static str> {
        Ok(())
    }
    fn observe_process(&mut self, process: Option<SessionProcess>) {
        self.calls.lock().unwrap().driver_processes.push(process);
    }
    fn poll(&mut self) -> LongProgress {
        self.states.pop_front().unwrap_or(LongProgress::Running)
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        self.calls.lock().unwrap().driver_aborts += 1;
        Ok(())
    }
}

fn unit() -> LongWorkUnit {
    LongWorkUnit {
        id: "save-a-route-1".into(),
        duration_seconds: 1200,
        definition_sha256: "a".repeat(64),
        route_sha256: crate::autotune::research::route_driver::schedule_sha256_of(&[
            crate::autotune::research::route_driver::RouteStep {
                phase: "route".into(),
                seconds: 1200,
            },
        ]),
        script_sha256: crate::autotune::research::long_receipt::fixture_input(1).script_sha256,
        helper_sha256: Some("e".repeat(64)),
        destination_sha256: None,
        scene: None,
    }
}

fn record(definition: &str) -> LongSessionRecord {
    LongSessionRecord {
        unit_id: "save-a-route-1".into(),
        definition_sha256: definition.into(),
        started_unix: 1000,
        ended_unix: 1000 + 1200,
        measurement_started_ms: 0,
        measurement_ended_ms: 1_200_000,
        settlement_started_ms: Some(1_200_000),
        settled_at_ms: Some(1_205_000),
        process: SessionProcess {
            pid: stutter_core::ids::Pid::new(4242),
            start_ticks: 9,
            uid: 1000,
        },
        phases: vec![Phase {
            name: "route".into(),
            started_unix: 1000,
            ended_unix: 2200,
            observed_ms: [0, 1_200_000],
        }],
        max_poll_gap_seconds: Some(1),
        input: Some(crate::autotune::research::long_receipt::fixture_input(1)),
        settled: true,
        runtime: None,
        scene: None,
    }
}

fn context(with_unit: bool, long: bool) -> DispatchContextV1 {
    let mut intent = crate::autotune::research::tests::intent();
    intent.child_study_sha256 = Some("c".repeat(64));
    if long {
        intent.long_attempt_seconds = Some(1800);
        intent.max_attempt_seconds = 1800;
        intent.long_work_unit = with_unit.then(unit);
    }
    DispatchContextV1 {
        schema_version: 1,
        slot: slot(),
        intent,
        tickets: Default::default(),
        spec: ArmSpec {
            tool_dir: "/t".into(),
            study_compat_data: "/s".into(),
            arm_env: Default::default(),
            steamapps: "/a".into(),
            proton_manifest: "/m".into(),
        },
    }
}

fn slot() -> AttemptSlot {
    AttemptSlot {
        study_sha256: "e".repeat(64),
        context_sha256: "f".repeat(64),
        index: 0,
        arm: ProtonSource::Ge,
        attempt: 0,
    }
}

fn host(
    states: Vec<LongProgress>,
    abort_fails: bool,
) -> (LongAttemptHost<Inner, Scripted>, Arc<Mutex<Calls>>) {
    let calls = Arc::new(Mutex::new(Calls::default()));
    let mut clock_reads = 0u32;
    let host = LongAttemptHost::new(
        Inner {
            calls: calls.clone(),
            witness: None,
            poll: None,
            abort_fails,
            steps: VecDeque::new(),
            target: Some(ChildTarget {
                pid: stutter_core::ids::Pid::new(4242),
                start_ticks: 9,
                uid: 1000,
            }),
        },
        Scripted {
            calls: calls.clone(),
            states: states.into(),
        },
    )
    .with_monotonic_clock(Box::new(move || {
        clock_reads += 1;
        Some(if clock_reads == 1 { 0 } else { 1_205_000 })
    }));
    (host, calls)
}

#[test]
fn a_verified_session_finishes_the_attempt_with_its_record_after_both_halves_settle() {
    let (mut host, calls) = host(
        vec![
            LongProgress::Running,
            LongProgress::Completed(Box::new(record(&"a".repeat(64)))),
        ],
        false,
    );
    host.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(host.poll(), Progress::Running));
    let Progress::Finished { evidence } = host.poll() else {
        panic!("a verified session finishes the attempt");
    };
    assert!(evidence.native_completion.is_none());
    assert_eq!(
        evidence.long_session.as_deref().unwrap().unit_id,
        "save-a-route-1"
    );
    let calls = calls.lock().unwrap();
    assert_eq!((calls.inner_aborts, calls.driver_aborts), (1, 1));
}

#[test]
fn a_record_for_another_unit_or_an_unsettled_game_never_finishes_it() {
    let (mut host, calls) = host(
        vec![LongProgress::Completed(Box::new(record(&"b".repeat(64))))],
        false,
    );
    host.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(
        host.poll(),
        Progress::Failed { code, .. } if code == "LongSessionNotTheAuthorizedUnit"
    ));
    assert_eq!(
        calls.lock().unwrap().inner_aborts,
        1,
        "the game is stopped first"
    );

    let (mut stuck, _) = host_stuck();
    stuck.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(
        stuck.poll(),
        Progress::Failed { code, .. } if code == "SettlementUnverified"
    ));
}

fn host_stuck() -> (LongAttemptHost<Inner, Scripted>, Arc<Mutex<Calls>>) {
    host(
        vec![LongProgress::Completed(Box::new(record(&"a".repeat(64))))],
        true,
    )
}

#[test]
fn without_a_driver_or_a_unit_a_long_attempt_is_refused_with_its_typed_reason() {
    let calls = Arc::new(Mutex::new(Calls::default()));
    let mut none = LongAttemptHost::new(
        Inner {
            calls: calls.clone(),
            witness: None,
            poll: None,
            abort_fails: false,
            steps: VecDeque::new(),
            target: None,
        },
        UnavailableDriver,
    );
    let error = none.launch(&slot(), &context(true, true)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<LaunchFailure>().unwrap().code,
        "BlockedNoLongSessionDriver"
    );
    assert_eq!(calls.lock().unwrap().launched, 0, "nothing was launched");
    assert_eq!(calls.lock().unwrap().inner_aborts, 0);

    let (mut unitless, calls) = host(vec![], false);
    let error = unitless.launch(&slot(), &context(false, true)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<LaunchFailure>().unwrap().code,
        "BlockedNoComparableLongWorkUnit"
    );
    assert_eq!(calls.lock().unwrap().launched, 0, "nothing was launched");
}

#[test]
fn a_long_launch_without_a_monotonic_origin_is_refused_before_launch() {
    let (mut host, calls) = host(vec![], false);
    host = host.with_monotonic_clock(Box::new(|| None));
    let error = host.launch(&slot(), &context(true, true)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<LaunchFailure>().unwrap().code,
        "LongSessionClockUnavailable"
    );
    assert_eq!(calls.lock().unwrap().launched, 0);
}

#[test]
fn a_discontinuous_monotonic_clock_settles_the_session_as_integrity_failure() {
    let (mut host, calls) = host(vec![LongProgress::Running], false);
    let mut values = VecDeque::from([10_000, 9_000]);
    host = host.with_monotonic_clock(Box::new(move || values.pop_front()));
    host.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(
        host.poll(),
        Progress::Failed {
            class: FailureClass::Integrity,
            code
        } if code == "LongSessionClockUnavailable"
    ));
    assert_eq!(calls.lock().unwrap().driver_aborts, 1);
    assert_eq!(calls.lock().unwrap().inner_aborts, 1);
}

#[test]
fn a_game_failure_wins_and_every_other_attempt_is_delegated_untouched() {
    let (mut failing, calls) = host(vec![], false);
    failing.inner.poll = Some(Progress::Failed {
        class: FailureClass::Health,
        code: "GpuReset".into(),
    });
    failing.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(
        failing.poll(),
        Progress::Failed { code, .. } if code == "GpuReset"
    ));
    assert_eq!(calls.lock().unwrap().driver_aborts, 1);

    let (mut plain, calls) = host(vec![LongProgress::Failed("never")], false);
    plain.inner.poll = Some(Progress::Running);
    plain.launch(&slot(), &context(true, false)).unwrap();
    assert!(matches!(plain.poll(), Progress::Running));
    assert_eq!(calls.lock().unwrap().driver_aborts, 0);
}

#[test]
fn a_long_hosts_stop_step_is_the_inner_hosts_and_the_session_is_stopped_either_way() {
    use super::super::steam_host::StopStep;
    // The inner host settles: the step settles, and the session driver was stopped.
    let (mut settled, calls) = host(Vec::new(), false);
    assert_eq!(settled.abort_step(), StopStep::Settled);
    assert_eq!(calls.lock().unwrap().inner_aborts, 1);
    let (mut stuck, _) = host(Vec::new(), true);
    assert_eq!(stuck.abort_step(), StopStep::Unsettled);
}

/// A game proven gone is not a settled attempt while its session is unproven; no lease or token is released.
#[test]
fn a_session_whose_teardown_is_not_proven_is_not_settled_even_with_the_game_gone() {
    use super::super::steam_host::StopStep;
    let (mut host, calls) = host(Vec::new(), false);
    calls.lock().unwrap().retire_fails = true;
    assert_eq!(host.abort_step(), StopStep::Unsettled);
    let (mut blocking, calls) = self::host(Vec::new(), false);
    calls.lock().unwrap().retire_fails = true;
    assert!(blocking.abort().is_err());
    let (mut fine, _) = self::host(Vec::new(), false);
    assert!(fine.abort().is_ok());
}

/// A finished session is reported only once the game tree is proven gone, one bounded step per poll: while the stop is
/// pending the attempt stays running and nothing is attested.
#[test]
fn a_session_that_completes_is_finished_only_after_its_stop_settles_across_polls() {
    use super::super::steam_host::StopStep;
    let (mut host, calls) = host(
        vec![LongProgress::Completed(Box::new(record(&"a".repeat(64))))],
        false,
    );
    host.inner.steps = VecDeque::from([StopStep::Pending, StopStep::Pending, StopStep::Settled]);
    host.launch(&slot(), &context(true, true)).unwrap();
    assert!(matches!(host.poll(), Progress::Running));
    assert!(matches!(host.poll(), Progress::Running));
    let Progress::Finished { evidence } = host.poll() else {
        panic!("the settled stop finishes the attempt");
    };
    assert!(evidence.long_session.unwrap().settled);
    assert_eq!(
        calls.lock().unwrap().inner_aborts,
        0,
        "the blocking stop is never used"
    );
}

/// What the game had mapped travels in the sealed record; another build's files refuse the attempt, and a session whose
/// runtime was never read carries none (which verification then does not count as the arm's runtime).
#[test]
fn the_loaded_runtime_is_recorded_and_another_builds_files_refuse_the_session() {
    use crate::autotune::research::loaded_runtime::{RuntimeBinding, RuntimeWitness};
    let run = |witness: Option<RuntimeWitness>| {
        let calls = Arc::new(Mutex::new(Calls::default()));
        let mut host = LongAttemptHost::new(
            Inner {
                calls: calls.clone(),
                witness,
                poll: None,
                abort_fails: false,
                steps: VecDeque::new(),
                target: None,
            },
            Scripted {
                calls,
                states: vec![LongProgress::Completed(Box::new(record(&"a".repeat(64))))].into(),
            },
        )
        .with_monotonic_clock(Box::new({
            let mut reads = VecDeque::from([0, 1_205_000, 1_205_000]);
            move || reads.pop_front()
        }));
        host.launch(&slot(), &context(true, true)).unwrap();
        host.poll()
    };
    let result = run(Some(RuntimeWitness::fixture_matched()));
    let Progress::Finished { evidence } = result else {
        panic!("a matched runtime finishes: {result:?}");
    };
    assert!(evidence.long_session.unwrap().runtime.unwrap().matched());
    let mut other = RuntimeWitness::fixture_matched();
    other.binding = RuntimeBinding::Mismatched;
    assert!(matches!(
        run(Some(other)),
        Progress::Failed { code, .. } if code == "RuntimeIdentityMismatch"
    ));
    let Progress::Finished { evidence } = run(None) else {
        panic!("an unread runtime still seals the session");
    };
    assert!(evidence.long_session.unwrap().runtime.is_none());
    let mut partial = RuntimeWitness::fixture_matched();
    partial.runtime.vkd3d_loaded = false;
    assert!(!partial.matched());
}

mod scene {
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
            max_silence_seconds: 2_000,
        }
    }

    /// Reports what it is told to, one event per look, always about the process it is asked about.
    struct Fixture {
        events: VecDeque<SceneEvent>,
        delay_first: bool,
    }

    impl SceneProvider for Fixture {
        fn kind(&self) -> &str {
            "fixture"
        }
        fn observe(&mut self, process: SessionProcess, now_ms: u64) -> Vec<SceneObservation> {
            if std::mem::take(&mut self.delay_first) {
                return Vec::new();
            }
            self.events
                .pop_front()
                .map(|event| SceneObservation {
                    at_ms: now_ms,
                    pid: process.pid,
                    start_ticks: process.start_ticks,
                    event,
                })
                .into_iter()
                .collect()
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
        for _ in 0..2 {
            assert!(matches!(host.poll(), Progress::Running));
        }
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
        assert_eq!(scene.observations.len(), 4);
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
        for _ in 0..2 {
            assert!(matches!(host.poll(), Progress::Running));
        }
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
}
