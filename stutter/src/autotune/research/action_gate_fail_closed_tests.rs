use super::{
    super::state::{parse_tasks, steady_identity, task_entries, thread_is_gone},
    *,
};

mod fail_closed {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn state(identity: Option<(u64, u32)>, tid: u32, cpus: &str) -> KernelState {
        KernelState {
            root_pid: Some(4242),
            cpus_allowed: "0-15".into(),
            cgroup: "0::/a".into(),
            tasks: [(4242, "0-15".to_owned()), (tid, cpus.to_owned())].into(),
            processes: [
                (
                    4242,
                    ProcessKernelState {
                        parent_pid: 1,
                        start_ticks: identity.map_or(99, |identity| identity.0),
                        uid: identity.map_or(1000, |identity| identity.1),
                        cgroup: "0::/a".into(),
                    },
                ),
                (
                    tid,
                    ProcessKernelState {
                        parent_pid: 4242,
                        start_ticks: 100,
                        uid: identity.map_or(1000, |identity| identity.1),
                        cgroup: "0::/a".into(),
                    },
                ),
            ]
            .into(),
            identity,
        }
    }

    fn probed(shared: &Arc<Mutex<Option<KernelState>>>) -> ActionGate {
        let shared = shared.clone();
        gate().with_state_probe(Box::new(move |_, _| shared.lock().unwrap().clone()))
    }

    #[test]
    fn an_experiment_reported_with_nothing_identifying_it_never_progresses() {
        let mut g = gate();
        assert!(g.permit(Some(CPU), target(), NOW));
        let mut unattributed = view(true, 0, Some(1));
        unattributed.holdings.clear();
        g.observe(unattributed);
        g.observe(view(false, 0, Some(0)));
        let evidence = g.evidence();
        assert!(!evidence.clean && !evidence.kernel_state_proven);
        assert!(evidence.settled.is_empty());
    }

    #[test]
    fn a_reused_pid_a_moved_thread_or_a_dead_probe_is_not_a_restoration() {
        let original = state(Some((99, 1000)), 4243, "0-15");
        for (after, what) in [
            (state(Some((100, 1000)), 4243, "0-15"), "the pid was reused"),
            (
                state(Some((99, 1000)), 4243, "2-3"),
                "a worker thread is still pinned",
            ),
            (state(Some((99, 0)), 4243, "0-15"), "another owner"),
        ] {
            let shared = Arc::new(Mutex::new(Some(original.clone())));
            let mut g = probed(&shared);
            assert!(g.permit(Some(CPU), target(), NOW));
            g.observe(view(true, 0, Some(1)));
            *shared.lock().unwrap() = Some(after);
            g.observe(view(false, 0, Some(0)));
            assert!(!g.evidence().clean, "{what}");
            assert!(g.evidence().receipts.is_empty(), "{what}");
        }
    }

    #[test]
    fn a_thread_that_exited_is_not_a_difference_but_a_moved_one_is() {
        let original = state(Some((99, 1000)), 4243, "0-15");
        let mut gone = original.clone();
        gone.tasks.remove(&4243);
        assert!(
            gone.restored_to(&original),
            "an exited thread is not a difference"
        );
        let moved = state(Some((99, 1000)), 4243, "1");
        assert!(!moved.restored_to(&original));
        // A thread the original never saw has no trustworthy baseline mask.
        let mut spawned = original.clone();
        spawned.tasks.insert(9999, "1".into());
        assert!(!spawned.restored_to(&original));
    }

    #[test]
    fn a_new_or_reused_descendant_process_is_not_a_restoration() {
        let mut original = state(Some((99, 1000)), 4243, "0-15");
        original.processes.insert(
            4243,
            ProcessKernelState {
                parent_pid: 4242,
                start_ticks: 100,
                uid: 1000,
                cgroup: "0::/a".into(),
            },
        );
        let mut gone = original.clone();
        gone.processes.remove(&4243);
        assert!(
            gone.restored_to(&original),
            "an exited descendant is no longer owned"
        );
        let mut new = original.clone();
        new.processes.insert(
            5000,
            ProcessKernelState {
                parent_pid: 4242,
                start_ticks: 101,
                uid: 1000,
                cgroup: "0::/a".into(),
            },
        );
        assert!(
            !new.restored_to(&original),
            "a new descendant has no original state"
        );
        let mut reused = original.clone();
        reused.processes.get_mut(&4243).unwrap().start_ticks = 101;
        assert!(
            !reused.restored_to(&original),
            "a reused PID is a different process"
        );
        let mut reparented = original.clone();
        reparented.processes.get_mut(&4243).unwrap().parent_pid = 7;
        assert!(
            !reparented.restored_to(&original),
            "a live descendant reparented outside the tree is not proven restored"
        );
    }

    #[test]
    fn an_interrupted_restoration_stays_restoring_until_the_kernel_agrees() {
        let original = state(Some((99, 1000)), 4243, "0-15");
        let shared = Arc::new(Mutex::new(Some(original.clone())));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CPU), target(), NOW));
        *shared.lock().unwrap() = Some(state(Some((99, 1000)), 4243, "1"));
        g.observe(view(true, 0, Some(1)));
        g.observe(view(false, 0, Some(0)));
        g.observe(view(false, 0, Some(0)));
        assert!(g.is_busy() && !g.evidence().clean);
        *shared.lock().unwrap() = Some(original);
        g.observe(view(false, 0, Some(0)));
        assert!(g.evidence().clean && g.evidence().kernel_state_proven);
    }
}

#[test]
fn an_unreadable_live_thread_is_not_an_exited_one() {
    use std::io::{Error, ErrorKind};
    let ok = |cpus: &str| Ok(format!("Name:\tgame\nCpus_allowed_list:\t{cpus}\n"));
    let tasks = parse_tasks([(1u32, ok("0-15")), (2, ok("2-3"))].into_iter()).unwrap();
    assert_eq!(tasks.len(), 2);
    // A thread that exited while being read is simply gone.
    let exited = parse_tasks(
        [
            (1u32, ok("0-15")),
            (2, Err(Error::from(ErrorKind::NotFound))),
        ]
        .into_iter(),
    )
    .unwrap();
    assert_eq!(exited.keys().copied().collect::<Vec<_>>(), [1]);
    // A thread that is still there but cannot be read makes the whole answer unknown.
    assert_eq!(
        parse_tasks(
            [
                (1u32, ok("0-15")),
                (2, Err(Error::from(ErrorKind::PermissionDenied)))
            ]
            .into_iter()
        ),
        None
    );
    // A status with no CPU list at all is not a restoration either.
    assert_eq!(
        parse_tasks([(1u32, Ok("Name:\tx\n".to_owned()))].into_iter()),
        None
    );
}

mod rebinding {
    use super::*;

    fn next_target() -> ChildTarget {
        ChildTarget {
            pid: stutter_core::ids::Pid::new(5555),
            start_ticks: 123,
            uid: 1000,
        }
    }

    #[test]
    fn each_attempt_is_its_own_process_and_its_own_scope_and_outcomes_accumulate() {
        let mut g = gate();
        // First attempt: apply, keep nothing, restore.
        assert!(g.permit(Some(CPU), target(), NOW));
        g.observe(view(true, 0, Some(1)));
        g.observe(view(false, 0, Some(0)));
        assert_eq!(g.evidence().settled, [(CPU, Decision::Revert)]);
        // The same action cannot be tried again on the same process...
        assert!(!g.permit(Some(CPU), target(), NOW));
        // ...nor on the next launch's process until the gate is moved onto it.
        assert!(!g.permit(Some(CPU), next_target(), NOW));
        assert!(g.rebind(next_target()));
        assert!(
            !g.permit(Some(CPU), target(), NOW),
            "the old process is no longer the target"
        );
        assert!(g.permit(Some(CPU), next_target(), NOW));
    }

    #[test]
    fn the_gate_does_not_move_while_an_action_is_outstanding_or_before_it_is_armed() {
        let mut g = gate();
        assert!(g.permit(Some(CPU), target(), NOW));
        assert!(!g.rebind(next_target()), "busy with an outstanding action");
        let mut unarmed = ActionGate::unarmed(Box::new(|| None));
        assert!(!unarmed.rebind(next_target()));
    }

    #[test]
    fn what_earlier_attempts_settled_stays_in_the_evidence() {
        let state = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
        let mut g = probed_gate(&state);
        for (index, process) in [target(), next_target()].into_iter().enumerate() {
            if index > 0 {
                assert!(g.rebind(process));
            }
            assert!(g.permit(Some(CPU), process, NOW));
            *state.lock().unwrap() = reported_state("2-3", "0::/a");
            // The controller's manager holds the action on this attempt's own process.
            let mut held = view(true, 0, Some(1));
            held.holdings[0].pid = Some(process.pid);
            g.observe(held);
            *state.lock().unwrap() = reported_state("0-15", "0::/a");
            g.observe(view(false, 0, Some(0)));
        }
        let evidence = g.evidence();
        assert!(evidence.clean && evidence.kernel_state_proven);
        assert_eq!(evidence.settled.len(), 2);
        assert_eq!(evidence.receipts.len(), 2);
    }
}

#[test]
fn a_truncated_or_failed_thread_listing_leaves_the_state_unknown() {
    use std::{ffi::OsString, path::PathBuf};
    let item = |tid: u32| {
        Ok((
            OsString::from(tid.to_string()),
            PathBuf::from(format!("/t/{tid}")),
        ))
    };
    // A complete listing, with an entry that vanished while listing skipped.
    let vanished = Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    let listed = task_entries([item(1), vanished, item(2)].into_iter(), 4).unwrap();
    assert_eq!(
        listed.iter().map(|(tid, _)| *tid).collect::<Vec<_>>(),
        vec![1, 2]
    );
    // More threads than the bound: unknown, never the first few passed off as the whole.
    assert_eq!(task_entries((0..5).map(item), 4), None);
    assert_eq!(task_entries((0..4).map(item), 4).map(|l| l.len()), Some(4));
    // A listing that fails part-way for any other reason (the old `.flatten()` dropped these).
    let denied = Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
    assert_eq!(
        task_entries([item(1), denied, item(2)].into_iter(), 4),
        None
    );
    // A name that is not a thread id is not a thread.
    let odd = Ok((OsString::from("zero"), PathBuf::from("/t/zero")));
    assert_eq!(task_entries([item(1), odd].into_iter(), 4), None);
}

#[test]
fn a_process_that_changed_during_the_capture_has_no_identity() {
    let target = |pid: u32, ticks: u64| ChildTarget {
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks: ticks,
        uid: 1000,
    };
    assert_eq!(
        steady_identity(Some(target(7, 50)), Some(target(7, 50))),
        Some((50, 1000))
    );
    // The pid was reused part-way (another start time), or either observation failed.
    assert_eq!(
        steady_identity(Some(target(7, 50)), Some(target(7, 51))),
        None
    );
    assert_eq!(steady_identity(Some(target(7, 50)), None), None);
    assert_eq!(steady_identity(None, Some(target(7, 50))), None);
    // The live state of this very process is capturable, with an identity.
    let own = procfs_state_with_known_processes(std::process::id(), &[]).expect("own state");
    assert!(own.identity.is_some() && !own.tasks.is_empty());
}

#[test]
fn a_thread_that_exited_while_being_read_is_gone_not_unreadable() {
    let esrch = || std::io::Error::from_raw_os_error(libc::ESRCH);
    assert!(thread_is_gone(&esrch()));
    assert!(thread_is_gone(&std::io::Error::from(
        std::io::ErrorKind::NotFound
    )));
    // A live thread that cannot be read (permission) is still unknown, not exited.
    assert!(!thread_is_gone(&std::io::Error::from(
        std::io::ErrorKind::PermissionDenied
    )));
    // So an exited thread is skipped by both stages of the capture, and the others still answer.
    let status = |cpus: &str| Ok(format!("Name:\tx\nCpus_allowed_list:\t{cpus}\n"));
    let tasks =
        parse_tasks([(1u32, status("0-3")), (2, Err(esrch())), (3, status("2"))].into_iter())
            .unwrap();
    assert_eq!(tasks.keys().copied().collect::<Vec<_>>(), vec![1, 3]);
    let listed = task_entries(
        [
            Ok((
                std::ffi::OsString::from("1"),
                std::path::PathBuf::from("/t/1"),
            )),
            Err(esrch()),
        ]
        .into_iter(),
        4,
    )
    .unwrap();
    assert_eq!(listed.len(), 1);
}
