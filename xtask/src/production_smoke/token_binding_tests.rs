use std::{cell::Cell, path::Path};

use super::{
    evidence::{TaskPlacement, moved_tasks},
    transaction::{Judgement, Target, interrupt_if_shown, ledger_binds},
};

const STATE: &str = "/var/lib/stutter/worker-u";
const RESTORE: &str = "/var/lib/stutter/worker-u/experiments/1/restore.json";

/// One cgroup token in the worker's serialised shape, naming thread `tid` of process 10.
fn cgroup(tid: u32, started: u64, restored: bool, boot: &str) -> String {
    format!(
        r#"{{"boot_id":"{boot}","restored":{restored},"token":{{"kind":"CgroupRestore","records":[
            {{"tid":{tid},"identity":{{"tid":{tid},"process_pid":10,"starttime_ticks":{started},
            "process_starttime_ticks":null}}}}]}}}}"#
    )
}

/// One affinity token as the worker's ledger holds it: no records, only the file and the plan's process tree.
fn affinity(tree_pid: u32, tree_started: u64, path: &str) -> String {
    format!(
        r#"{{"boot_id":"b","token":{{"kind":"cpu-affinity-restore-file","restore_path":"{path}",
            "affected_tasks":1}},"plan":{{"plan_file":{{"executable":{{"kind":"cpu_affinity_profile",
            "plan":{{"tree_pid":{tree_pid},"tree_starttime_ticks":{tree_started}}}}}}}}}}}"#
    )
}

fn restore(records_key: &str, tid: u32, started: u64) -> String {
    format!(
        r#"{{"schema_version":1,"{records_key}":[{{"tid":{tid},"process_pid":10,"task_starttime_ticks":{started},
            "original_mask":[],"applied_mask":[]}}]}}"#
    )
}

fn binds(entries: &[String], moved: &[(u32, u64)], file: Option<String>) -> anyhow::Result<bool> {
    let read = |_: &Path| -> anyhow::Result<String> {
        file.clone()
            .ok_or_else(|| anyhow::anyhow!("no such restore file"))
    };
    let target = Target {
        pid: 10,
        started: 100,
        moved,
    };
    ledger_binds(
        &format!("[{}]", entries.join(",")),
        "b",
        Path::new(STATE),
        &target,
        &read,
    )
}

#[test]
fn a_cgroup_token_binds_only_this_boots_records_of_every_moved_thread() {
    let moved = [(11, 500)];
    assert!(binds(&[cgroup(11, 500, false, "b")], &moved, None).unwrap());
    // Another thread, an earlier holder of the thread id, a restored token, a token of an earlier boot.
    for unrelated in [
        cgroup(12, 500, false, "b"),
        cgroup(11, 499, false, "b"),
        cgroup(11, 500, true, "b"),
        cgroup(11, 500, false, "earlier"),
    ] {
        assert!(!binds(&[unrelated], &moved, None).unwrap());
    }
    // One moved thread of two is not the transaction, and two tokens that each fit leave it unknown which it is.
    assert!(
        !binds(
            &[cgroup(11, 500, false, "b")],
            &[(11, 500), (12, 501)],
            None
        )
        .unwrap()
    );
    let twice = [cgroup(11, 500, false, "b"), cgroup(11, 500, false, "b")];
    assert!(!binds(&twice, &moved, None).unwrap());
    assert!(!binds(&[cgroup(11, 500, false, "b")], &[], None).unwrap());
    assert!(binds(&["not json".to_owned()], &moved, None).is_err());
}

#[test]
fn an_affinity_token_binds_through_its_plan_and_its_restore_file() {
    let moved = [(11, 500)];
    for key in ["records", "affinity_records"] {
        assert!(
            binds(
                &[affinity(10, 100, RESTORE)],
                &moved,
                Some(restore(key, 11, 500))
            )
            .unwrap()
        );
    }
    let fits = || Some(restore("records", 11, 500));
    // A reused process id, another process, another thread in the file.
    assert!(!binds(&[affinity(10, 99, RESTORE)], &moved, fits()).unwrap());
    assert!(!binds(&[affinity(20, 100, RESTORE)], &moved, fits()).unwrap());
    let other = Some(restore("records", 12, 500));
    assert!(!binds(&[affinity(10, 100, RESTORE)], &moved, other).unwrap());
    // A file that cannot be read, or outside the worker's state, is an error rather than a binding.
    assert!(binds(&[affinity(10, 100, RESTORE)], &moved, None).is_err());
    for outside in [
        "/etc/restore.json",
        "/var/lib/stutter/worker-u/../x/restore.json",
    ] {
        assert!(binds(&[affinity(10, 100, outside)], &moved, fits()).is_err());
    }
}

#[test]
fn nothing_but_a_fresh_outstanding_judgement_reaches_the_signal() {
    let signalled = Cell::new(0_u32);
    let run = |judged: Judgement, same: bool, resolved: Option<bool>| {
        interrupt_if_shown(
            &judged,
            || same,
            || resolved,
            || {
                signalled.set(signalled.get() + 1);
                Ok(())
            },
        )
        .unwrap()
    };
    let outstanding = || Judgement::Outstanding;
    for refused in [
        run(Judgement::Resolved, true, Some(false)),
        run(
            Judgement::NotShown("unreadable ledger".into()),
            true,
            Some(false),
        ),
        run(outstanding(), false, Some(false)),
        run(outstanding(), true, Some(true)),
        run(outstanding(), true, None),
    ] {
        assert!(refused.is_err());
    }
    assert_eq!(signalled.get(), 0);
    assert_eq!(run(outstanding(), true, Some(false)), Ok(()));
    assert_eq!(signalled.get(), 1);
}

#[test]
fn only_a_surviving_thread_with_another_cpu_list_has_moved() {
    let task = |tid, started, allowed: &str| TaskPlacement {
        tid,
        started,
        allowed: allowed.to_owned(),
    };
    let original = [task(10, 1, "0-7"), task(11, 2, "0-7"), task(12, 3, "0-7")];
    // Thread 12's id was reused and 13 is new: neither is a thread that moved.
    let now = [
        task(10, 1, "0-7"),
        task(11, 2, "2-3"),
        task(12, 9, "2-3"),
        task(13, 4, "2-3"),
    ];
    assert_eq!(moved_tasks(&original, &now), [(11, 2)]);
}
