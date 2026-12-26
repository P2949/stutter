use std::{cell::RefCell, collections::VecDeque};

use super::*;
use crate::autotune::research::launch_txn::{LaunchOutcome, run};

struct FakeBus {
    replies: VecDeque<Result<Vec<Value>, BusFault>>,
    calls: Vec<(String, String, String)>,
}

impl FakeBus {
    fn new(replies: Vec<Result<Vec<Value>, BusFault>>) -> Self {
        Self {
            replies: replies.into(),
            calls: Vec::new(),
        }
    }
}

impl ManagerBus for FakeBus {
    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        permit().map_err(|_| BusFault::NotSent)?;
        self.call(path, interface, member, signature, body)
    }

    fn call(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        _: &str,
        _: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        self.calls
            .push((path.into(), interface.into(), member.into()));
        self.replies.pop_front().unwrap_or(Err(BusFault::Uncertain))
    }
}

fn request() -> UserLaunchRequest {
    UserLaunchRequest {
        unit_name: "stutter-research-0123456789abcdef-0000.service".into(),
        body: vec![1, 2, 3],
    }
}

fn job() -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Path("/org/freedesktop/systemd1/job/1".into())])
}

fn start(reply: Result<Vec<Value>, BusFault>) -> Result<(), SendError> {
    DbusUserManagerPort::new(FakeBus::new(vec![reply])).send_start(&request(), &mut || Ok(()))
}

#[test]
fn the_fixed_request_is_sent_once_to_the_manager_start_method() {
    let mut port = DbusUserManagerPort::new(FakeBus::new(vec![job()]));
    assert!(port.send_start(&request(), &mut || Ok(())).is_ok());
    assert_eq!(
        port.bus.calls,
        [(
            MANAGER_PATH.to_owned(),
            MANAGER_INTERFACE.to_owned(),
            "StartTransientUnit".to_owned()
        )]
    );
}

#[test]
fn only_nonexecuting_failures_are_rejections_everything_else_is_a_lost_ack() {
    let remote = |e: &str| Err(BusFault::Remote(e.into()));
    assert!(matches!(
        start(Err(BusFault::NotSent)),
        Err(SendError::Rejected)
    ));
    assert!(matches!(
        start(remote("org.freedesktop.DBus.Error.InvalidArgs")),
        Err(SendError::Rejected)
    ));
    assert!(matches!(
        start(remote("org.freedesktop.DBus.Error.AccessDenied")),
        Err(SendError::Rejected)
    ));
    // The unit may be our own earlier request.
    assert!(matches!(
        start(remote("org.freedesktop.systemd1.UnitExists")),
        Err(SendError::AckLost)
    ));
    assert!(matches!(
        start(Err(BusFault::Uncertain)),
        Err(SendError::AckLost)
    ));
    assert!(matches!(
        start(Ok(vec![Value::Str("not a job".into())])),
        Err(SendError::AckLost)
    ));
}

fn state_of(replies: Vec<Result<Vec<Value>, BusFault>>) -> anyhow::Result<UnitState> {
    DbusUserManagerPort::new(FakeBus::new(replies)).unit_state(&request().unit_name)
}

fn unit_path() -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Path("/org/freedesktop/systemd1/unit/u".into())])
}

fn active_state(state: &str) -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Variant(Box::new(Value::Str(state.into())))])
}

fn pending_job(id: u32) -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Variant(Box::new(Value::Struct(vec![
        Value::U32(id),
        Value::Path("/".into()),
    ])))])
}

#[test]
fn unit_states_map_conservatively() {
    assert_eq!(
        state_of(vec![Err(BusFault::Remote(NO_SUCH_UNIT.into()))]).unwrap(),
        UnitState::Absent
    );
    for live in ["active", "activating", "deactivating", "reloading"] {
        assert_eq!(
            state_of(vec![unit_path(), active_state(live)]).unwrap(),
            UnitState::Active
        );
    }
    assert_eq!(
        state_of(vec![unit_path(), active_state("failed"), pending_job(0)]).unwrap(),
        UnitState::Finished
    );
    // A failed unit with a queued (restart) job is not finished.
    assert_eq!(
        state_of(vec![unit_path(), active_state("failed"), pending_job(3)]).unwrap(),
        UnitState::Active
    );
    // Inactive with a queued job has not started; with no job it is finished.
    assert_eq!(
        state_of(vec![unit_path(), active_state("inactive"), pending_job(7)]).unwrap(),
        UnitState::Active
    );
    assert_eq!(
        state_of(vec![unit_path(), active_state("inactive"), pending_job(0)]).unwrap(),
        UnitState::Finished
    );
    assert!(state_of(vec![unit_path(), active_state("mystery")]).is_err());
    assert!(state_of(vec![Err(BusFault::Uncertain)]).is_err());
    assert!(state_of(vec![Err(BusFault::Remote("other".into()))]).is_err());
}

#[test]
fn a_hostile_unit_name_is_refused_before_any_call() {
    let mut port = DbusUserManagerPort::new(FakeBus::new(Vec::new()));
    assert!(port.unit_state("../evil.service").is_err());
    assert!(port.unit_state("a b.service").is_err());
    assert!(port.unit_state("noservice").is_err());
    assert!(port.bus.calls.is_empty());
}

#[test]
fn a_lost_ack_with_no_unit_stays_ambiguous_through_the_transaction() {
    // Lost start reply, then three absent snapshots: no proof of non-execution exists.
    let absent = || Err(BusFault::Remote(NO_SUCH_UNIT.into()));
    let mut port = DbusUserManagerPort::new(FakeBus::new(vec![
        Err(BusFault::Uncertain),
        absent(),
        absent(),
        absent(),
    ]));
    let outcome = run(&mut port, &request(), &mut |_| Ok(()), &mut || Ok(())).unwrap();
    assert!(matches!(outcome, LaunchOutcome::Ambiguous(_)));
    // Exactly one start call was ever made.
    assert_eq!(
        port.bus
            .calls
            .iter()
            .filter(|(_, _, m)| m == "StartTransientUnit")
            .count(),
        1
    );
}

#[test]
fn a_late_unit_after_a_lost_ack_is_observed_not_resent() {
    let absent = || Err(BusFault::Remote(NO_SUCH_UNIT.into()));
    let mut port = DbusUserManagerPort::new(FakeBus::new(vec![
        Err(BusFault::Uncertain),
        absent(),
        unit_path(),
        active_state("active"),
    ]));
    let outcome = run(&mut port, &request(), &mut |_| Ok(()), &mut || Ok(())).unwrap();
    assert_eq!(outcome, LaunchOutcome::Running);
}

struct Aging {
    id: u32,
    fresh: std::rc::Rc<std::cell::Cell<bool>>,
    log: std::rc::Rc<RefCell<Vec<u32>>>,
}

impl ManagerBus for Aging {
    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        permit().map_err(|_| BusFault::NotSent)?;
        self.call(path, interface, member, signature, body)
    }

    fn call(
        &mut self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
        _: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        self.log.borrow_mut().push(self.id);
        Ok(Vec::new())
    }
}

impl Freshness for Aging {
    fn is_fresh(&self) -> bool {
        self.fresh.get()
    }
}

#[test]
fn an_expired_manager_is_replaced_by_a_fresh_authentication_before_every_call() {
    let log = std::rc::Rc::new(RefCell::new(Vec::new()));
    let mut next = 0;
    let l = log.clone();
    let mut bus = ReauthenticatingBus::new(move || {
        next += 1;
        Ok(Aging {
            id: next,
            // Each authentication yields its own manager, fresh until it is expired.
            fresh: std::rc::Rc::new(std::cell::Cell::new(true)),
            log: l.clone(),
        })
    });
    // The first call authenticates, and a still-fresh manager is reused.
    bus.call("/", "i", "m", "", &[]).unwrap();
    bus.call("/", "i", "m", "", &[]).unwrap();
    assert_eq!(*log.borrow(), [1, 1]);
    // Once the attestation expires the old manager is never used again.
    bus.current.as_ref().unwrap().fresh.set(false);
    bus.call("/", "i", "m", "", &[]).unwrap();
    assert_eq!(*log.borrow(), [1, 1, 2]);
}

/// A manager whose revalidation takes `verify` seconds on a hand-stepped clock.
struct Slow {
    clock: std::rc::Rc<std::cell::Cell<u64>>,
    verify: u64,
    sent: std::rc::Rc<std::cell::Cell<u32>>,
}

impl ManagerBus for Slow {
    fn call(
        &mut self,
        _: &str,
        _: &str,
        member: &str,
        _: &str,
        _: &[u8],
    ) -> Result<Vec<Value>, BusFault> {
        if member != "StartTransientUnit" {
            return Err(BusFault::Remote(NO_SUCH_UNIT.into()));
        }
        self.sent.set(self.sent.get() + 1);
        job()
    }

    fn call_permitted(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        signature: &str,
        body: &[u8],
        permit: &mut LaunchPermit,
    ) -> Result<Vec<Value>, BusFault> {
        self.clock.set(self.clock.get() + self.verify);
        permit().map_err(|_| BusFault::NotSent)?;
        self.call(path, interface, member, signature, body)
    }
}

impl Freshness for Slow {
    fn is_fresh(&self) -> bool {
        true
    }
}

/// A50-01: the deadline is judged after the transport's last blocking work, a slow revalidation or a reconnect.
#[test]
fn a_deadline_crossed_during_the_transports_own_checks_sends_no_start_request() {
    for (reconnect, verify, sends) in [(0, 10, 0), (10, 0, 0), (4, 5, 0), (1, 1, 1)] {
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        let sent = std::rc::Rc::new(std::cell::Cell::new(0));
        let (at, count) = (clock.clone(), sent.clone());
        let bus = ReauthenticatingBus::new(move || {
            at.set(at.get() + reconnect);
            Ok(Slow {
                clock: at.clone(),
                verify,
                sent: count.clone(),
            })
        });
        let mut port = DbusUserManagerPort::new(bus);
        let mut gate = || {
            anyhow::ensure!(clock.get() < 8, "expired");
            Ok(())
        };
        let outcome = run(&mut port, &request(), &mut |_| Ok(()), &mut gate).unwrap();
        assert_eq!(sent.get(), sends, "reconnect {reconnect} verify {verify}");
        assert_eq!(
            outcome == LaunchOutcome::NeverStarted,
            sends == 0,
            "{outcome:?}"
        );
    }
}

#[test]
fn a_failed_reauthentication_sends_nothing() {
    let mut bus: ReauthenticatingBus<Aging, _> =
        ReauthenticatingBus::new(|| Err(anyhow::anyhow!("session changed")));
    assert_eq!(bus.call("/", "i", "m", "", &[]), Err(BusFault::NotSent));
}

fn id_reply(bytes: &[u8]) -> Result<Vec<Value>, BusFault> {
    Ok(vec![Value::Variant(Box::new(Value::Array(
        bytes.iter().map(|byte| Value::Byte(*byte)).collect(),
    )))])
}

fn invocation_of(replies: Vec<Result<Vec<Value>, BusFault>>) -> anyhow::Result<Option<String>> {
    DbusUserManagerPort::new(FakeBus::new(replies)).unit_invocation(&request().unit_name)
}

#[test]
fn the_invocation_id_is_read_as_hex_and_zero_or_missing_means_unknown() {
    let mut id = [0u8; 16];
    id[0] = 0xde;
    id[15] = 0x01;
    assert_eq!(
        invocation_of(vec![unit_path(), id_reply(&id)])
            .unwrap()
            .as_deref(),
        Some("de000000000000000000000000000001")
    );
    // A never-started unit has the all-zero id, which is unknown rather than a match.
    assert_eq!(
        invocation_of(vec![unit_path(), id_reply(&[0; 16])]).unwrap(),
        None
    );
    // No such unit is absent, not an error.
    assert_eq!(
        invocation_of(vec![Err(BusFault::Remote(NO_SUCH_UNIT.into()))]).unwrap(),
        None
    );
    // A malformed id, or a failed lookup, is an error and never a guess.
    assert!(invocation_of(vec![unit_path(), id_reply(&[1, 2, 3])]).is_err());
    assert!(invocation_of(vec![Err(BusFault::Uncertain)]).is_err());
    assert!(
        DbusUserManagerPort::new(FakeBus::new(Vec::new()))
            .unit_invocation("../evil.service")
            .is_err()
    );
}
