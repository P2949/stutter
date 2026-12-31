//! The one call the driver makes to start an attempt through the user manager: run the launch
//! transaction with every phase made durable before the request can leave, then record the
//! outcome. It never retries and never interprets ambiguity as "not started".

use std::fs::File;

use super::{
    driver::LaunchUnresolved,
    launch_record::{record_outcome_with_invocation, record_phase},
    launch_txn::{LaunchOutcome, UserManagerPort, run},
    user_launcher::UserLaunchRequest,
};

/// A unit just started may not report its invocation id yet (the job is queued, the id all zero, or one query failed).
/// Fifteen seconds in all: a start job can stay queued behind others for seconds, and the record is written once.
const INVOCATION_QUERIES: usize = 60;
const INVOCATION_PAUSE: std::time::Duration =
    std::time::Duration::from_millis(if cfg!(test) { 1 } else { 250 });

/// The started unit's invocation id, asked a bounded number of times: the record is written once, so a transient miss
/// would otherwise leave the launch unbound for good. Nothing is ever sent again, and an id that never appears (a unit
/// already collected) leaves the launch unresolved.
fn observe_invocation(mut query: impl FnMut() -> anyhow::Result<Option<String>>) -> Option<String> {
    for attempt in 1..=INVOCATION_QUERIES {
        match query() {
            Ok(Some(invocation)) => return Some(invocation),
            Ok(None) | Err(_) if attempt < INVOCATION_QUERIES => {
                std::thread::sleep(INVOCATION_PAUSE);
            }
            Ok(None) | Err(_) => {}
        }
    }
    None
}

/// What the driver must do next.
#[derive(Debug, PartialEq, Eq)]
pub enum LaunchDecision {
    /// The unit is running; continue to observe the attempt.
    Proceed,
    /// Nothing was or will be started: the attempt may be sealed as a refused launch.
    Refused,
    /// The unit already ran and ended; the detached game tree must still be settled.
    NeedsSettlement,
    /// The effect of the request is unknown: no seal, no retry, independent recovery only.
    NeedsRecovery(&'static str),
}

/// `attempt_dir` is the attempt's private directory. A failed durable write before sending
/// aborts without sending; a failed outcome write leaves the already-durable `Sent` record,
/// which recovery reads as an unsettled launch.
/// `gate` is the last time-sensitive check before the request is sent (see `launch_txn::run`).
pub fn start_attempt(
    port: &mut dyn UserManagerPort,
    attempt_dir: &File,
    request: &UserLaunchRequest,
    gate: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<LaunchDecision> {
    let unit = request.unit_name.clone();
    let outcome = run(
        port,
        request,
        &mut |phase| record_phase(attempt_dir, phase, &unit),
        gate,
    )?;
    // The request was already sent: if the outcome cannot be made durable, the effect stays
    // unresolved rather than becoming a plain error a caller could read as a refusal.
    // Tie later observations to this exact invocation, so a same-named replacement unit can never
    // be mistaken for the request that was sent.
    let invocation = match outcome {
        LaunchOutcome::Running | LaunchOutcome::FinishedAlready => {
            observe_invocation(|| port.unit_invocation(&unit))
        }
        _ => None,
    };
    // Without an invocation id nothing later can be tied to this request.
    let outcome = match outcome {
        LaunchOutcome::Running if invocation.is_none() => {
            LaunchOutcome::Ambiguous("the running unit reported no invocation id")
        }
        other => other,
    };
    if record_outcome_with_invocation(attempt_dir, &unit, &outcome, invocation.as_deref()).is_err()
    {
        return Ok(LaunchDecision::NeedsRecovery(
            "the launch outcome could not be recorded",
        ));
    }
    Ok(match outcome {
        LaunchOutcome::Running => LaunchDecision::Proceed,
        LaunchOutcome::NeverStarted => LaunchDecision::Refused,
        LaunchOutcome::FinishedAlready => LaunchDecision::NeedsSettlement,
        LaunchOutcome::Ambiguous(reason) => LaunchDecision::NeedsRecovery(reason),
    })
}

/// The `AttemptHost::launch` view of `start_attempt`: success only when the unit is running, a
/// plain error only when nothing was or will be started, and `LaunchUnresolved` for everything
/// else so the driver never seals, aborts or retries a request that may still start.
pub fn launch_through_manager(
    port: &mut dyn UserManagerPort,
    attempt_dir: &File,
    request: &UserLaunchRequest,
    gate: &mut dyn FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    match start_attempt(port, attempt_dir, request, gate)? {
        LaunchDecision::Proceed => Ok(()),
        LaunchDecision::Refused => anyhow::bail!("the user manager refused the launch request"),
        // The launcher already ended, but Steam hands off to the game: its tree is unsettled.
        LaunchDecision::NeedsSettlement => Err(LaunchUnresolved(
            "the launcher ended and the detached game tree is unsettled",
        )
        .into()),
        LaunchDecision::NeedsRecovery(reason) => Err(LaunchUnresolved(reason).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::VecDeque, rc::Rc};

    use super::*;
    use crate::autotune::research::{
        launch_record::{RecordedOutcome, read_launch_record, request_settled},
        launch_txn::{SendError, UnitState},
    };

    const UNIT: &str = "stutter-research-0123456789abcdef-0000.service";

    struct Fake {
        send: Option<Result<(), SendError>>,
        states: VecDeque<UnitState>,
        sent_when: Rc<RefCell<Option<bool>>>,
        invocation: Option<String>,
        dir: File,
    }

    impl UserManagerPort for Fake {
        fn send_start(
            &mut self,
            _: &UserLaunchRequest,
            permit: &mut crate::autotune::research::launch_txn::LaunchPermit,
        ) -> Result<(), SendError> {
            permit().map_err(|_| SendError::Rejected)?;
            // The Sent record must already be durable at the moment the request leaves.
            let record = read_launch_record(&self.dir, crate::syscall::geteuid());
            *self.sent_when.borrow_mut() = record.ok().map(|record| record.sent);
            self.send.take().unwrap_or(Err(SendError::AckLost))
        }
        fn unit_state(&mut self, _: &str) -> anyhow::Result<UnitState> {
            Ok(self.states.pop_front().unwrap_or(UnitState::Absent))
        }
        fn proves_never_executable(&mut self, _: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
        fn unit_invocation(&mut self, _: &str) -> anyhow::Result<Option<String>> {
            Ok(self.invocation.clone())
        }
    }

    fn request() -> UserLaunchRequest {
        UserLaunchRequest {
            unit_name: UNIT.into(),
            body: Vec::new(),
        }
    }

    fn attempt(
        send: Result<(), SendError>,
        states: &[UnitState],
    ) -> (LaunchDecision, File, Option<bool>) {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            tmp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
        let seen = Rc::new(RefCell::new(None));
        let mut port = Fake {
            send: Some(send),
            states: states.iter().copied().collect(),
            sent_when: seen.clone(),
            invocation: Some("feedface".into()),
            dir: dir.try_clone().unwrap(),
        };
        let decision = start_attempt(&mut port, &dir, &request(), &mut || Ok(())).unwrap();
        // Keep the tempdir alive until the caller is done with the directory handle.
        std::mem::forget(tmp);
        let sent_when = *seen.borrow();
        (decision, dir, sent_when)
    }

    #[test]
    fn a_late_invocation_id_is_still_bound_and_the_wait_is_bounded() {
        let mut replies = VecDeque::from([
            Err(anyhow::anyhow!("bus busy")),
            Ok(None),
            Ok(Some("feedface".to_owned())),
        ]);
        let observed = observe_invocation(|| replies.pop_front().unwrap_or(Ok(None)));
        assert_eq!(observed.as_deref(), Some("feedface"));

        let mut asked = 0;
        assert_eq!(
            observe_invocation(|| {
                asked += 1;
                Ok(None)
            }),
            None
        );
        assert_eq!(asked, INVOCATION_QUERIES);
    }

    #[test]
    fn a_running_unit_that_never_reports_an_invocation_is_ambiguous() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            tmp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
        let mut port = Fake {
            send: Some(Ok(())),
            states: [UnitState::Active].into_iter().collect(),
            sent_when: Rc::new(RefCell::new(None)),
            invocation: None,
            dir: dir.try_clone().unwrap(),
        };
        let decision = start_attempt(&mut port, &dir, &request(), &mut || Ok(())).unwrap();
        assert!(
            matches!(decision, LaunchDecision::NeedsRecovery(_)),
            "{decision:?}"
        );
        let record = read_launch_record(&dir, crate::syscall::geteuid()).unwrap();
        assert_eq!(record.outcome, Some(RecordedOutcome::Ambiguous));
        assert!(!request_settled(&record, Some(UnitState::Finished), None));
    }

    #[test]
    fn the_sent_record_is_durable_before_the_request_leaves() {
        let (decision, dir, sent_when) = attempt(Ok(()), &[UnitState::Active]);
        assert_eq!(decision, LaunchDecision::Proceed);
        assert_eq!(sent_when, Some(true));
        let record = read_launch_record(&dir, crate::syscall::geteuid()).unwrap();
        assert_eq!(record.outcome, Some(RecordedOutcome::Running));
        // The confirmed unit's invocation is bound to the durable outcome.
        assert_eq!(record.invocation_id.as_deref(), Some("feedface"));
        // A running unit is not settled.
        assert!(!request_settled(&record, Some(UnitState::Active), None));
    }

    #[test]
    fn a_lost_ack_with_no_unit_needs_recovery_and_stays_unsettled() {
        let (decision, dir, _) = attempt(Err(SendError::AckLost), &[]);
        assert!(matches!(decision, LaunchDecision::NeedsRecovery(_)));
        let record = read_launch_record(&dir, crate::syscall::geteuid()).unwrap();
        assert_eq!(record.outcome, Some(RecordedOutcome::Ambiguous));
        assert!(!request_settled(&record, Some(UnitState::Absent), None));
    }

    #[test]
    fn a_rejected_request_is_refused_and_settled() {
        let (decision, dir, _) = attempt(Err(SendError::Rejected), &[]);
        assert_eq!(decision, LaunchDecision::Refused);
        let record = read_launch_record(&dir, crate::syscall::geteuid()).unwrap();
        assert!(request_settled(&record, None, None));
    }

    #[test]
    fn a_finished_unit_still_needs_the_game_tree_settled() {
        let (decision, ..) = attempt(Err(SendError::AckLost), &[UnitState::Finished]);
        assert_eq!(decision, LaunchDecision::NeedsSettlement);
    }

    #[test]
    fn an_unrecordable_outcome_after_sending_stays_unresolved() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            tmp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
        // An existing outcome file makes the write-once outcome record fail after the send.
        crate::autotune::research::report_store::write_new(&dir, "launch-outcome-v1.json", b"x")
            .unwrap();
        let mut port = Fake {
            send: Some(Ok(())),
            states: [UnitState::Active].into(),
            sent_when: Rc::new(RefCell::new(None)),
            invocation: Some("feedface".into()),
            dir: dir.try_clone().unwrap(),
        };
        let decision = start_attempt(&mut port, &dir, &request(), &mut || Ok(())).unwrap();
        assert!(matches!(decision, LaunchDecision::NeedsRecovery(_)));
    }

    fn through(send: Result<(), SendError>, states: &[UnitState]) -> anyhow::Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(
            tmp.path(),
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let dir = File::from(crate::syscall::open_dir_no_symlinks(tmp.path()).unwrap());
        let mut port = Fake {
            send: Some(send),
            states: states.iter().copied().collect(),
            sent_when: Rc::new(RefCell::new(None)),
            invocation: Some("feedface".into()),
            dir: dir.try_clone().unwrap(),
        };
        launch_through_manager(&mut port, &dir, &request(), &mut || Ok(()))
    }

    #[test]
    fn only_a_running_unit_succeeds_and_only_a_rejection_is_a_plain_error() {
        assert!(through(Ok(()), &[UnitState::Active]).is_ok());
        let refused = through(Err(SendError::Rejected), &[]).unwrap_err();
        assert!(refused.downcast_ref::<LaunchUnresolved>().is_none());
    }

    #[test]
    fn ambiguity_and_a_finished_launcher_are_unresolved_never_a_refusal() {
        for result in [
            through(Err(SendError::AckLost), &[]),
            through(Ok(()), &[]),
            through(Err(SendError::AckLost), &[UnitState::Finished]),
        ] {
            let error = result.unwrap_err();
            assert!(error.downcast_ref::<LaunchUnresolved>().is_some());
        }
    }
}
