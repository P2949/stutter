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
    /// What each successive read of the display answers; unreadable once exhausted.
    displays: VecDeque<Option<String>>,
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
    fn display_sha256(&mut self) -> Option<String> {
        self.displays.pop_front().flatten()
    }
    fn arm_spec(&mut self, _: &AttemptSlot) -> anyhow::Result<ArmSpec> {
        unreachable!("not armed in these tests")
    }
    fn attempt_index(&mut self) -> Option<u32> {
        Some(0)
    }
    fn take_thermal(&mut self) -> Option<crate::autotune::research::thermal::ThermalContext> {
        crate::autotune::research::thermal::ThermalContext::steady_fixture()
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
        display_sha256: Some("9".repeat(64)),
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
            displays: VecDeque::new(),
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
fn a_session_whose_display_changed_is_not_a_result() {
    let digest = |c: &str| Some(c.repeat(64));
    for (at_end, valid) in [(digest("a"), true), (digest("b"), false), (None, false)] {
        let done = LongProgress::Completed(Box::new(record(&"a".repeat(64))));
        let (mut host, _) = host(vec![done], false);
        host.inner.displays = VecDeque::from([digest("a"), at_end]);
        host.launch(&slot(), &context(true, true)).unwrap();
        match host.poll() {
            Progress::Finished { evidence } => {
                assert!(valid);
                let record = evidence.long_session.unwrap();
                assert_eq!(record.display_sha256, digest("a"));
            }
            Progress::Failed { code, .. } => {
                assert!(!valid);
                assert_eq!(code, "DisplayChanged");
            }
            other => panic!("unexpected {other:?}"),
        }
    }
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
        evidence.thermal,
        crate::autotune::research::thermal::ThermalContext::steady_fixture(),
        "a long session records its thermal context as a short attempt does"
    );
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
            displays: VecDeque::new(),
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
                displays: VecDeque::new(),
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

#[path = "long_host_scene_tests.rs"]
mod scene;

#[test]
fn long_sessions_are_one_comparison_only_in_a_recorded_consistent_thermal_context() {
    use crate::autotune::research::{report, thermal::ThermalContext};
    let intent = crate::autotune::research::tests::intent();
    let consistent = |second: Option<ThermalContext>| {
        let evidence = [ThermalContext::steady_fixture(), second]
            .into_iter()
            .enumerate()
            .map(|(slot, thermal)| {
                let item = report::AttemptEvidenceV1 {
                    schema_version: 1,
                    slot_index: slot as u32,
                    average_fps: 1.0,
                    native_completion: None,
                    long_session: Some(Box::new(LongSessionRecord {
                        runtime: Some(
                            crate::autotune::research::loaded_runtime::RuntimeWitness::fixture_matched(),
                        ),
                        ..record(&"a".repeat(64))
                    })),
                    thermal,
                    identity: None,
                };
                (slot as u32, item)
            })
            .collect();
        report::evidence_context_consistent(&evidence, &intent)
    };
    assert!(consistent(ThermalContext::steady_fixture()));
    assert!(!consistent(None), "an unrecorded context is not consistent");
    let mut hot = ThermalContext::steady_fixture().unwrap();
    hot.start.cpu_mc = Some(80_000);
    assert!(!consistent(Some(hot)), "a hot start is another condition");
}
