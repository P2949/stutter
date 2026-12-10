use super::{
    super::state::{ProcIdentity, descendant_processes, procfs_tree_state_at},
    *,
};

#[test]
fn the_real_proc_reader_sees_this_process_and_nothing_for_a_missing_one() {
    // A capture refuses a tree that gains a descendant while it is read, which tests spawning children beside this one
    // can do; only that expected-success read waits for a quiet one.
    let me = (0..1_000)
        .find_map(|_| {
            let state = procfs_state_with_known_processes(std::process::id(), &[]);
            if state.is_none() {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            state
        })
        .expect("own state");
    assert!(!me.cpus_allowed.is_empty() && !me.cgroup.is_empty());
    assert!(me.processes.contains_key(&std::process::id()));
    assert_eq!(procfs_state_with_known_processes(u32::MAX, &[]), None);
}

#[test]
fn process_tree_enumerator_follows_only_current_descendants() {
    let inventory = [
        (
            1,
            ProcIdentity {
                parent_pid: 0,
                start_ticks: 1,
                uid: 0,
            },
        ),
        (
            10,
            ProcIdentity {
                parent_pid: 1,
                start_ticks: 10,
                uid: 1000,
            },
        ),
        (
            11,
            ProcIdentity {
                parent_pid: 10,
                start_ticks: 11,
                uid: 1000,
            },
        ),
        (
            12,
            ProcIdentity {
                parent_pid: 1,
                start_ticks: 12,
                uid: 1000,
            },
        ),
    ]
    .into_iter()
    .collect();

    assert_eq!(descendant_processes(10, &inventory), Some([10, 11].into()));
    assert_eq!(descendant_processes(99, &inventory), None);
}

#[test]
fn proc_reader_records_every_descendant_process_and_thread() {
    let root = tempfile::tempdir().unwrap();
    for (pid, parent, start, cpus, cgroup) in [
        (10, 1, 100, "0-15", "0::/game"),
        (11, 10, 200, "2-3", "0::/game/worker"),
    ] {
        let process = root.path().join(pid.to_string());
        std::fs::create_dir_all(&process).unwrap();
        let mut fields = vec!["0".to_owned(); 20];
        fields[0] = "S".into();
        fields[1] = parent.to_string();
        fields[19] = start.to_string();
        std::fs::write(
            process.join("stat"),
            format!("{pid} (fixture) {}", fields.join(" ")),
        )
        .unwrap();
        std::fs::write(
            process.join("status"),
            format!("Name:\tfixture\nCpus_allowed_list:\t{cpus}\n"),
        )
        .unwrap();
        std::fs::write(process.join("cgroup"), format!("{cgroup}\n")).unwrap();
        let task = process.join("task").join(pid.to_string());
        std::fs::create_dir_all(&task).unwrap();
        std::fs::write(
            task.join("status"),
            format!("Name:\tfixture\nCpus_allowed_list:\t{cpus}\n"),
        )
        .unwrap();
    }

    let captured = procfs_tree_state_at(root.path(), 10, &[]).expect("complete process tree");
    assert_eq!(captured.processes.len(), 2);
    assert_eq!(captured.processes[&11].cgroup, "0::/game/worker");
    assert_eq!(captured.tasks.get(&10).map(String::as_str), Some("0-15"));
    assert_eq!(captured.tasks.get(&11).map(String::as_str), Some("2-3"));

    let mut fields = vec!["0".to_owned(); 20];
    fields[0] = "S".into();
    fields[1] = "1".into();
    fields[19] = "200".into();
    std::fs::write(
        root.path().join("11/stat"),
        format!("11 (fixture) {}", fields.join(" ")),
    )
    .unwrap();
    let current = procfs_tree_state_at(root.path(), 10, &[11]).expect("known process readback");
    assert_eq!(current.processes[&11].parent_pid, 1);
    assert!(
        !current.restored_to(&captured),
        "a still-live child reparented out of the tree is retained and rejected"
    );
}

mod attribution {
    use stutter_core::ids::{ExperimentId, Pid};

    use super::*;

    fn held(id: &str, action: ResearchAction, pid: u32) -> Holding {
        Holding {
            experiment_id: ExperimentId::new(id),
            action: Some(action),
            pid: Some(Pid::new(pid)),
            measurement: Some((0, u64::MAX)),
        }
    }

    fn with(holdings: Vec<Holding>, active: bool, kept: usize, tokens: Option<u32>) -> GateView {
        GateView {
            holdings,
            ..view(active, kept, tokens)
        }
    }

    #[test]
    fn the_permitted_actions_own_experiment_is_the_transaction_in_the_receipt() {
        let state = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
        let mut g = probed_gate(&state);
        assert!(g.permit(Some(CPU), target(), NOW));
        *state.lock().unwrap() = reported_state("2-3", "0::/a");
        g.observe(with(vec![held("exp-1", CPU, 4242)], true, 0, Some(1)));
        g.observe(with(vec![held("exp-1", CPU, 4242)], true, 0, Some(1)));
        g.note_ended(
            &ExperimentId::new("exp-1"),
            (
                "reverted",
                "regressed",
                serde_json::json!({ "objective": "x" }),
            ),
        );
        *state.lock().unwrap() = reported_state("0-15", "0::/a");
        g.observe(with(vec![], false, 0, Some(0)));
        let evidence = g.evidence();
        assert!(evidence.clean && evidence.kernel_state_proven);
        assert_eq!(
            evidence.receipts[0].transaction,
            Some(ExperimentId::new("exp-1"))
        );
        assert_eq!(
            evidence.receipts[0].ended,
            Some((
                "reverted".into(),
                "regressed".into(),
                serde_json::json!({ "objective": "x" })
            ))
        );
        let json = g.evidence().receipts_json();
        assert_eq!(json[0]["controller_ended"], "reverted");
        assert_eq!(json[0]["controller_evidence"]["objective"], "x");
    }

    #[test]
    fn another_action_another_process_or_another_experiment_is_not_attributable() {
        for foreign in [
            held("exp-1", CGROUP, 4242),
            held("exp-1", CPU, 999),
            held("exp-2", CPU, 4242),
        ] {
            let mut g = gate();
            assert!(g.permit(Some(CPU), target(), NOW));
            g.observe(with(vec![held("exp-1", CPU, 4242)], true, 0, Some(1)));
            // Something else is held beside it: the evidence cannot be about the permitted action.
            g.observe(with(
                vec![held("exp-1", CPU, 4242), foreign],
                true,
                0,
                Some(2),
            ));
            g.observe(with(vec![], false, 0, Some(0)));
            let evidence = g.evidence();
            assert!(!evidence.clean, "a foreign holding is never clean");
            assert!(!evidence.kernel_state_proven);
        }
    }

    #[test]
    fn re_arming_for_a_new_child_starts_from_clean_receipts() {
        let state = std::sync::Arc::new(std::sync::Mutex::new(reported_state("0-15", "0::/a")));
        let mut g = probed_gate(&state);
        assert!(g.permit(Some(CPU), target(), NOW));
        *state.lock().unwrap() = reported_state("2-3", "0::/a");
        g.observe(with(vec![held("exp-1", CPU, 4242)], true, 0, Some(1)));
        *state.lock().unwrap() = reported_state("0-15", "0::/a");
        g.observe(with(vec![], false, 0, Some(0)));
        assert!(g.disarm().clean);
        assert!(g.arm(ActionChildScope::new([CPU], target(), NOW + 60)));
        assert!(g.evidence().receipts.is_empty() && g.evidence().clean);
    }
}

#[test]
fn an_attempt_treated_off_never_permits_an_action_and_arming_resets_it() {
    let mut g = gate();
    g.set_attempt_on(false);
    assert!(
        !g.permit(Some(CPU), target(), NOW),
        "an Off attempt applies nothing"
    );
    assert!(!g.is_busy());
    g.set_attempt_on(true);
    assert!(g.permit(Some(CPU), target(), NOW));
    // A new child's arming starts from permitting again.
    let mut again = gate();
    again.set_attempt_on(false);
    assert!(again.arm(ActionChildScope::new([CPU], target(), NOW + 60)));
    assert!(again.permit(Some(CPU), target(), NOW));
}
