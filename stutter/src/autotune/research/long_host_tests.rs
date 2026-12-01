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
}

struct Inner {
    calls: Arc<Mutex<Calls>>,
    witness: Option<crate::autotune::research::loaded_runtime::RuntimeWitness>,
    poll: Option<Progress>,
    abort_fails: bool,
    steps: VecDeque<crate::autotune::research::steam_host::StopStep>,
}

impl AttemptHost for Inner {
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
    fn check(&mut self, _: &LongWorkUnit) -> Result<(), &'static str> {
        Ok(())
    }
    fn start(&mut self, _: &LongWorkUnit) -> Result<(), &'static str> {
        Ok(())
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
    }
}

fn record(definition: &str) -> LongSessionRecord {
    LongSessionRecord {
        unit_id: "save-a-route-1".into(),
        definition_sha256: definition.into(),
        started_unix: 1000,
        ended_unix: 1000 + 1200,
        process: SessionProcess {
            pid: stutter_core::ids::Pid::new(4242),
            start_ticks: 9,
            uid: 1000,
        },
        phases: vec![Phase {
            name: "route".into(),
            started_unix: 1000,
            ended_unix: 2200,
            observed_ms: [(1000) * 1_000, (2200) * 1_000],
        }],
        max_poll_gap_seconds: Some(1),
        input: Some(crate::autotune::research::long_receipt::fixture_input(1)),
        settled: true,
        runtime: None,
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
    (
        LongAttemptHost::new(
            Inner {
                calls: calls.clone(),
                witness: None,
                poll: None,
                abort_fails,
                steps: VecDeque::new(),
            },
            Scripted {
                calls: calls.clone(),
                states: states.into(),
            },
        ),
        calls,
    )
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
        },
        UnavailableDriver,
    );
    let error = none.launch(&slot(), &context(true, true)).unwrap_err();
    assert_eq!(
        error.downcast_ref::<LaunchFailure>().unwrap().code,
        "BlockedNoLongSessionDriver"
    );
    // A driver that cannot play the unit refuses before Steam is asked for anything.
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

    // A benchmark attempt never touches the driver.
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
    // The inner host cannot be proven settled: the step is unsettled, never settled by the session alone.
    let (mut stuck, _) = host(Vec::new(), true);
    assert_eq!(stuck.abort_step(), StopStep::Unsettled);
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
            },
            Scripted {
                calls,
                states: vec![LongProgress::Completed(Box::new(record(&"a".repeat(64))))].into(),
            },
        );
        host.launch(&slot(), &context(true, true)).unwrap();
        host.poll()
    };
    let Progress::Finished { evidence } = run(Some(RuntimeWitness::fixture_matched())) else {
        panic!("a matched runtime finishes");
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
