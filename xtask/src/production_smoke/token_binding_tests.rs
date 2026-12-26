use super::{
    evidence::{TaskPlacement, moved_tasks},
    ledger_binds,
};

/// A ledger with one unrestored token in the worker's shape, naming thread `tid` of process 10.
fn ledger(tid: u32, started: u64, restored: bool) -> String {
    format!(
        r#"[{{"restored":{restored},"token":{{"kind":"CgroupRestore","records":[
            {{"tid":{tid},"identity":{{"tid":{tid},"process_pid":10,"starttime_ticks":{started},
            "process_starttime_ticks":null}}}}]}}}}]"#
    )
}

#[test]
fn a_token_binds_only_the_moved_threads_it_records() {
    let moved = [(11, 500)];
    assert!(ledger_binds(&ledger(11, 500, false), 10, &moved).unwrap());
    // Another thread of the process, an earlier holder of the thread id, another process, a restored token: none binds,
    // though each leaves the same placement to be seen.
    for unrelated in [
        ledger(12, 500, false),
        ledger(11, 499, false),
        ledger(11, 500, true),
    ] {
        assert!(!ledger_binds(&unrelated, 10, &moved).unwrap());
    }
    assert!(!ledger_binds(&ledger(11, 500, false), 20, &moved).unwrap());
    assert!(ledger_binds("not json", 10, &moved).is_err());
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
