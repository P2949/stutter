use super::*;
use crate::autotune::research::action_child::ActionChildScope;
const CPU: ResearchAction = ResearchAction::CpuAffinityProfile;
const CGROUP: ResearchAction = ResearchAction::CgroupPlacement;
const NOW: u64 = 1_000;

fn target() -> ChildTarget {
    ChildTarget {
        pid: stutter_core::ids::Pid::new(4242),
        start_ticks: 99,
        uid: 1000,
    }
}

fn gate() -> ActionGate {
    ActionGate::new(
        ActionChildScope::new([CPU, CGROUP], target(), NOW + 60),
        Box::new(|| None),
    )
}

fn reported_state(cpus: &str, cgroup: &str) -> KernelState {
    KernelState {
        root_pid: Some(4242),
        cpus_allowed: cpus.into(),
        cgroup: cgroup.into(),
        tasks: [(4242, cpus.to_owned())].into(),
        processes: Default::default(),
        identity: None,
    }
}

fn probed_gate(state: &std::sync::Arc<std::sync::Mutex<KernelState>>) -> ActionGate {
    let state = state.clone();
    gate().with_state_probe(Box::new(move |_, _| Some(state.lock().unwrap().clone())))
}

fn view(active: bool, kept: usize, tokens: Option<u32>) -> GateView {
    // Whatever is held is the permitted CPU action of the frozen process, in one experiment.
    let holdings = (0..usize::from(active) + kept)
        .map(|_| Holding {
            experiment_id: stutter_core::ids::ExperimentId::new("exp-1"),
            action: Some(CPU),
            pid: Some(stutter_core::ids::Pid::new(4242)),
            measurement: Some((0, u64::MAX)),
        })
        .collect();
    GateView {
        holdings,
        experiment_active: active,
        kept_actions: kept,
        outstanding_tokens: tokens,
    }
}

#[test]
fn only_an_authorized_action_on_the_frozen_process_is_permitted() {
    let mut g = gate();
    assert!(!g.permit(None, target(), NOW), "not a game action");
    let wrong = ChildTarget { uid: 0, ..target() };
    assert!(!g.permit(Some(CPU), wrong, NOW), "not the frozen process");
    assert!(
        !g.permit(Some(CPU), target(), NOW + 61),
        "outside the window"
    );
    assert!(g.permit(Some(CPU), target(), NOW));
    // One at a time: a second candidate is refused while the first is outstanding.
    assert!(!g.permit(Some(CGROUP), target(), NOW));
}

#[test]
fn a_reverted_action_is_settled_only_when_the_worker_holds_no_token() {
    let state = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
    let mut g = probed_gate(&state);
    assert!(g.permit(Some(CPU), target(), NOW));
    *state.lock().unwrap() = reported_state("2-3", "0::/a");
    g.observe(view(true, 0, Some(1))); // applied, under measurement
    assert!(!g.evidence().clean);
    g.observe(view(true, 0, Some(1)));
    // The controller rolled it back, but the worker still holds a token: not yet restored.
    g.observe(view(false, 0, Some(1)));
    assert!(!g.evidence().clean && g.evidence().settled.is_empty());
    g.observe(view(false, 0, None));
    assert!(!g.evidence().clean, "an unknown token count is not zero");
    *state.lock().unwrap() = reported_state("0-15", "0::/a");
    g.observe(view(false, 0, Some(0)));
    assert!(g.evidence().clean);
    assert_eq!(g.evidence().settled, [(CPU, Decision::Revert)]);
    // The same action is never tried again; the other one may now run.
    assert!(!g.permit(Some(CPU), target(), NOW));
    assert!(g.permit(Some(CGROUP), target(), NOW));
    let disarmed = g.disarm();
    assert_eq!(disarmed.settled, [(CPU, Decision::Revert)]);
    assert_eq!(g.evidence().settled, [(CPU, Decision::Revert)]);
}

#[test]
fn controller_exposure_boundaries_are_bracketed_in_realtime_and_monotonic_domains() {
    use crate::metrics::source_clock::ClockBracket;
    let mut gate = gate();
    let sample = |mono: u64, unix: u64| ClockBracket {
        monotonic_before_ns: mono,
        boottime_ns: mono,
        realtime_ns: unix,
        monotonic_after_ns: mono + 10,
    };
    gate.measured = Some((11, 12));
    gate.last_observation_clock = Some(sample(1_000, 10_000_000_000));
    gate.capture_measurement_boundaries(Some(sample(2_000, 11_500_000_000)));
    gate.capture_measurement_boundaries(Some(sample(3_000, 12_500_000_000)));
    assert_eq!(
        gate.measure_from_clock,
        Some([sample(1_000, 10_000_000_000), sample(2_000, 11_500_000_000),])
    );
    assert_eq!(
        gate.measure_until_clock,
        Some([sample(2_000, 11_500_000_000), sample(3_000, 12_500_000_000),])
    );
}

#[test]
fn a_kept_action_stays_outstanding_until_the_controller_releases_it_and_the_worker_is_clear() {
    let state = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
    let mut g = probed_gate(&state);
    assert!(g.permit(Some(CPU), target(), NOW));
    *state.lock().unwrap() = reported_state("2-3", "0::/a");
    g.observe(view(true, 0, Some(1)));
    g.observe(view(false, 1, Some(1))); // kept
    assert!(!g.evidence().clean);
    assert!(
        !g.permit(Some(CGROUP), target(), NOW),
        "a kept action is still a live mutation"
    );
    g.observe(view(false, 1, Some(1)));
    *state.lock().unwrap() = reported_state("0-15", "0::/a");
    g.observe(view(false, 0, Some(0))); // released and restored
    assert_eq!(g.evidence().settled, [(CPU, Decision::Keep)]);
    assert!(g.evidence().clean);
}

#[test]
fn a_candidate_the_controller_never_applied_changes_nothing_and_counts_as_attempted() {
    let mut g = gate();
    assert!(g.permit(Some(CPU), target(), NOW));
    // The event ended with no experiment and nothing kept: the controller declined or failed.
    g.observe(view(false, 0, Some(0)));
    assert!(g.evidence().clean && g.evidence().settled.is_empty());
    assert!(
        !g.permit(Some(CPU), target(), NOW),
        "the refused action is not retried"
    );
}

#[test]
fn the_process_identity_comes_from_proc_and_a_missing_process_has_none() {
    let me = process_identity(std::process::id()).expect("own identity");
    assert_eq!(me.pid, stutter_core::ids::Pid::new(std::process::id()));
    assert!(me.start_ticks > 0);
    assert_eq!(me.uid, crate::syscall::geteuid());
    // Reading again gives the same start time: it identifies this process, not a reused pid.
    assert_eq!(process_identity(std::process::id()), Some(me));
    assert!(process_identity(u32::MAX - 7).is_none());
}

#[test]
fn the_runtime_reports_only_experiment_state_and_the_gate_reads_the_workers_tokens_itself() {
    use std::sync::atomic::{AtomicU32, Ordering};
    let tokens = Arc::new(AtomicU32::new(1));
    let probe = tokens.clone();
    let mut g = ActionGate::new(
        ActionChildScope::new([CPU], target(), NOW + 60),
        Box::new(move || Some(probe.load(Ordering::SeqCst))),
    );
    assert!(g.permit(Some(CPU), target(), NOW));
    assert!(g.is_busy());
    let own = vec![Holding {
        experiment_id: stutter_core::ids::ExperimentId::new("exp-1"),
        action: Some(CPU),
        pid: Some(stutter_core::ids::Pid::new(4242)),
        measurement: Some((0, u64::MAX)),
    }];
    g.observe_holdings(true, 0, own);
    g.observe_runtime(false, 0); // rolled back while the worker still holds a token
    assert!(g.is_busy());
    tokens.store(0, Ordering::SeqCst);
    g.observe_runtime(false, 0);
    assert!(!g.is_busy());
    assert_eq!(g.evidence().settled, [(CPU, Decision::Revert)]);
}

mod kernel_state {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn state(cpus: &str, cgroup: &str) -> KernelState {
        KernelState {
            cpus_allowed: cpus.into(),
            cgroup: cgroup.into(),
            ..Default::default()
        }
    }

    /// A gate whose probe reports whatever the test last stored (`None`: unreadable).
    fn probed(shared: &Arc<Mutex<Option<KernelState>>>) -> ActionGate {
        let shared = shared.clone();
        gate().with_state_probe(Box::new(move |_, _| shared.lock().unwrap().clone()))
    }

    fn revert(g: &mut ActionGate, tokens: Option<u32>) {
        g.observe(view(true, 0, Some(1)));
        g.observe(view(false, 0, tokens));
    }

    #[test]
    fn a_zero_token_count_with_the_wrong_kernel_state_is_not_a_restoration() {
        let shared = Arc::new(Mutex::new(Some(state("0-15", "0::/app.slice"))));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CPU), target(), NOW));
        // The action pinned the game; the controller rolled it back, the worker holds no token, but
        // the process is still pinned.
        *shared.lock().unwrap() = Some(state("2-3", "0::/app.slice"));
        revert(&mut g, Some(0));
        assert!(!g.evidence().clean && g.evidence().settled.is_empty());
        // Once the kernel really shows the original placement, it is accepted, with a receipt.
        *shared.lock().unwrap() = Some(state("0-15", "0::/app.slice"));
        g.observe(view(false, 0, Some(0)));
        let evidence = g.evidence();
        assert!(evidence.clean && evidence.kernel_state_proven);
        assert_eq!(evidence.receipts.len(), 1);
        assert_eq!(evidence.receipts[0].original, evidence.receipts[0].restored);
        assert_eq!(evidence.receipts[0].action, CPU);
    }

    #[test]
    fn a_controller_active_phase_without_a_kernel_effect_is_not_a_treatment() {
        let original = state("0-15", "0::/app.slice");
        let shared = Arc::new(Mutex::new(Some(original)));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CPU), target(), NOW));

        g.observe(view(true, 0, Some(0)));

        let evidence = g.evidence();
        assert!(
            !evidence.clean,
            "the contradictory active phase is retained as a failure"
        );
        assert!(
            evidence.receipts.is_empty(),
            "a no-op is not a treatment receipt"
        );
    }

    #[test]
    fn a_changed_cgroup_or_an_unreadable_process_is_not_restored() {
        let shared = Arc::new(Mutex::new(Some(state("0-15", "0::/app.slice"))));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CGROUP), target(), NOW));
        *shared.lock().unwrap() = Some(state("0-15", "0::/stutter.slice"));
        revert(&mut g, Some(0));
        assert!(!g.evidence().clean);
        *shared.lock().unwrap() = None;
        g.observe(view(false, 0, Some(0)));
        assert!(
            !g.evidence().clean,
            "a process that cannot be read is unproven"
        );
    }

    /// An administrator narrows the game's cpuset while the experiment runs. Reverting the action cannot return the
    /// original effective mask, and the gate does not read that clamp as a restoration; it stays an unproven restoration
    /// until the kernel again shows the original.
    #[test]
    fn an_external_cpuset_clamp_during_the_experiment_is_not_read_as_a_restoration() {
        let shared = Arc::new(Mutex::new(Some(state("0-15", "0::/app.slice"))));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CPU), target(), NOW));
        *shared.lock().unwrap() = Some(state("2-3", "0::/app.slice"));
        g.observe(view(true, 0, Some(1)));
        // The controller reverted and the worker holds no token, but the effective mask is the clamp, not the original.
        *shared.lock().unwrap() = Some(state("0-7", "0::/app.slice"));
        g.observe(view(false, 0, Some(0)));
        let evidence = g.evidence();
        assert!(
            !evidence.clean && evidence.receipts.is_empty(),
            "{evidence:?}"
        );
        assert!(
            evidence.superseded_externally,
            "the clamp is someone else's"
        );
        // The clamp lifts and the original mask returns: only now is it a restoration.
        *shared.lock().unwrap() = Some(state("0-15", "0::/app.slice"));
        g.observe(view(false, 0, Some(0)));
        assert!(g.evidence().clean && g.evidence().receipts.len() == 1);
    }

    /// The leader is back on its original CPUs while one thread is still pinned: a partial restoration is none.
    #[test]
    fn a_leader_restored_while_a_thread_is_still_pinned_is_not_a_restoration() {
        let with_threads = |leader: &str, thread: &str| KernelState {
            root_pid: Some(4242),
            cpus_allowed: leader.into(),
            cgroup: "0::/app.slice".into(),
            tasks: [(4242, leader.to_owned()), (4243, thread.to_owned())].into(),
            ..Default::default()
        };
        let shared = Arc::new(Mutex::new(Some(with_threads("0-15", "0-15"))));
        let mut g = probed(&shared);
        assert!(g.permit(Some(CPU), target(), NOW));
        *shared.lock().unwrap() = Some(with_threads("2-3", "2-3"));
        g.observe(view(true, 0, Some(1)));
        *shared.lock().unwrap() = Some(with_threads("0-15", "2-3"));
        g.observe(view(false, 0, Some(0)));
        assert!(!g.evidence().clean && g.evidence().receipts.is_empty());
        // The applied mask left on a thread is this action's own residue, not an outside change.
        assert!(!g.evidence().superseded_externally);
        *shared.lock().unwrap() = Some(with_threads("0-15", "0-15"));
        g.observe(view(false, 0, Some(0)));
        assert!(g.evidence().clean && g.evidence().receipts.len() == 1);
    }

    #[test]
    fn a_target_whose_state_cannot_be_read_is_never_permitted_an_action() {
        let shared = Arc::new(Mutex::new(None));
        let mut g = probed(&shared);
        assert!(!g.permit(Some(CPU), target(), NOW));
        assert!(!g.is_busy());
    }

    #[test]
    fn without_a_state_probe_the_kernel_state_is_never_claimed_proven() {
        let mut g = gate();
        assert!(g.permit(Some(CPU), target(), NOW));
        revert(&mut g, Some(0));
        let evidence = g.evidence();
        assert!(!evidence.clean && !evidence.kernel_state_proven && evidence.receipts.is_empty());
    }
}

#[test]
fn a_receipt_carries_the_worker_transaction_timeline_the_gate_saw() {
    use std::sync::atomic::{AtomicU64, Ordering};
    let clock = std::sync::Arc::new(AtomicU64::new(0));
    let reader = clock.clone();
    let kernel = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
    let kernel_reader = kernel.clone();
    let mut g = ActionGate::new(
        ActionChildScope::new([CPU], target(), NOW + 600),
        Box::new(|| Some(0)),
    )
    .with_state_probe(Box::new(move |_, _| {
        Some(kernel_reader.lock().unwrap().clone())
    }))
    .with_clock(Box::new(move || reader.load(Ordering::SeqCst)));
    assert!(g.permit(Some(CPU), target(), NOW + 5));
    clock.store(NOW + 10, Ordering::SeqCst);
    *kernel.lock().unwrap() = reported_state("2-3", "0::/a");
    g.observe(view(true, 0, Some(2))); // applied: the worker holds two tokens
    clock.store(NOW + 40, Ordering::SeqCst);
    g.observe(view(true, 0, Some(1)));
    clock.store(NOW + 70, Ordering::SeqCst);
    *kernel.lock().unwrap() = reported_state("0-15", "0::/a");
    g.observe(view(false, 0, Some(0))); // the controller rolled it back; the worker released everything
    let json = g.evidence().receipts_json();
    let receipt = &json[0];
    assert_eq!(receipt["permitted_unix"], NOW + 5);
    assert_eq!(
        receipt["applied_unix"],
        receipt["applied_clock"]["realtime_ns"].as_u64().unwrap() / 1_000_000_000
    );
    // The receipt carries the window the manager said it scores.
    assert_eq!(receipt["measure_from_unix"], 0);
    assert_eq!(receipt["measure_until_unix"], u64::MAX);
    assert_eq!(
        receipt["settled_unix"],
        receipt["settled_clock"]["realtime_ns"].as_u64().unwrap() / 1_000_000_000
    );
    assert!(
        receipt["applied_clock"]["monotonic_before_ns"]
            .as_u64()
            .is_some()
    );
    assert!(receipt["settled_clock"]["realtime_ns"].as_u64().is_some());
    assert!(
        receipt["settled_clock"]["monotonic_after_ns"]
            .as_u64()
            .unwrap()
            >= receipt["applied_clock"]["monotonic_before_ns"]
                .as_u64()
                .unwrap()
    );
    assert_eq!(receipt["peak_tokens"], 2);
    assert!(receipt["exited"].as_array().unwrap().is_empty());
}

#[path = "action_gate_fail_closed_tests.rs"]
mod fail_closed_tests;
#[path = "action_gate_procfs_tests.rs"]
mod procfs_tests;

/// This process's own captured state. A capture refuses a tree that gains a descendant while it is read, which tests
/// spawning children beside this one can do, so a read expected to succeed waits for a quiet one.
fn own_state_when_quiet() -> KernelState {
    (0..1_000)
        .find_map(|_| {
            let state = procfs_state_with_known_processes(std::process::id(), &[]);
            if state.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            state
        })
        .expect("own state")
}
