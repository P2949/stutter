use super::*;
use crate::actions::model::NiceRestoreRecord;

fn process(root: &Path, id: u32, start: u64) {
    let dir = root.join(id.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("stat"),
        format!("{id} (x) S 1 {}{start} 0\n", "0 ".repeat(17)),
    )
    .unwrap();
}

fn token(tasks: &[(u32, u64)]) -> RollbackToken {
    RollbackToken::NiceRestore {
        records: tasks
            .iter()
            .map(|&(tid, start)| {
                NiceRestoreRecord::new(
                    TaskRestoreIdentity {
                        tid: stutter_core::ids::Tid::new(tid),
                        process_pid: None,
                        starttime_ticks: Some(start),
                        comm: None,
                        exe: None,
                        process_starttime_ticks: None,
                    },
                    0,
                )
            })
            .collect(),
    }
}

#[test]
fn only_an_absent_or_replaced_task_has_exited() {
    let root = tempfile::tempdir().unwrap();
    process(root.path(), 10, 100);
    process(root.path(), 11, 999);
    // 10 is the same task, 11 is another task under a reused id, 12 is gone.
    let exits = token_exits(root.path(), &token(&[(10, 100), (11, 100), (12, 100)]));
    assert_eq!(exits.exited, BTreeSet::from([11, 12]));
    assert!(!exits.all);
    assert!(token_exits(root.path(), &token(&[(11, 100), (12, 100)])).all);
}

/// A52-09: the process lives on and the thread id is another thread's now.
#[test]
fn a_reused_thread_id_of_a_live_process_has_exited() {
    let root = tempfile::tempdir().unwrap();
    process(root.path(), 10, 100);
    process(root.path(), 11, 999);
    let applied = |task_start| RollbackToken::CpuAffinityRestoreFile {
        path: "/nonexistent".into(),
        affected_tasks: 1,
        applied: vec![crate::actions::AppliedAffinity {
            tid: stutter_core::ids::Tid::new(11),
            mask: "0".to_owned(),
            process_pid: Some(stutter_core::ids::Pid::new(10)),
            process_starttime_ticks: Some(100),
            task_starttime_ticks: task_start,
        }],
    };
    let replaced = token_exits(root.path(), &applied(Some(500)));
    assert!(replaced.all);
    assert!(
        !replaced.nothing_left,
        "its live process may hold threads that inherited the mask"
    );
    std::fs::remove_dir_all(root.path().join("10")).unwrap();
    assert!(token_exits(root.path(), &applied(Some(500))).nothing_left);
    process(root.path(), 10, 100);
    assert!(!token_exits(root.path(), &applied(Some(999))).all);
    assert!(
        !token_exits(root.path(), &applied(None)).all,
        "an older token cannot say"
    );
}

#[test]
fn an_unreadable_task_or_a_host_wide_token_never_counts_as_gone() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("10/stat")).unwrap();
    assert_eq!(
        token_exits(root.path(), &token(&[(10, 100)])),
        Exits::default()
    );
    assert_eq!(
        token_exits(root.path(), &token(&[])),
        Exits::default(),
        "no task named"
    );
    let host_wide = RollbackToken::VmKnobRestore {
        records: Vec::new(),
    };
    assert_eq!(token_exits(root.path(), &host_wide), Exits::default());
}

/// A52-02: the threads read back are the token's. One left pinned while no longer scored, or born while the action
/// held, keeps the restore unproved.
#[test]
fn the_tokens_threads_are_read_back_whether_or_not_they_are_still_scored() {
    use crate::{
        actions::token::AppliedAffinity,
        autotune::{
            active_config::verify_applied_affinity, live_experiment::rollback::still_inherited,
            observation::ActiveConfigSnapshot,
        },
    };
    let me: stutter_core::ids::Tid = std::process::id().into();
    let applied = [AppliedAffinity {
        tid: me,
        mask: "3".to_owned(),
        process_pid: None,
        process_starttime_ticks: None,
        task_starttime_ticks: None,
    }];
    let snapshot = |masks: &[(u32, &str)]| {
        let mut snapshot = ActiveConfigSnapshot::default();
        snapshot.affinity.per_tid = masks
            .iter()
            .map(|(tid, mask)| (*tid, (*mask).to_owned()))
            .collect();
        snapshot
    };
    let before = snapshot(&[(me.as_u32(), "0-3")]);
    let judged = |post: &[(u32, &str)]| {
        verify_applied_affinity(&applied, &before, &snapshot(post), &Default::default()).verified
    };
    assert!(judged(&[(me.as_u32(), "0-3")]));
    assert!(!judged(&[(me.as_u32(), "3")]));
    // Nothing read for a thread that is still there.
    assert!(!judged(&[]));
    // A thread born since, still carrying the mask only the action gave out.
    assert!(!judged(&[(me.as_u32(), "0-3"), (7, "3")]));
    assert!(judged(&[(me.as_u32(), "0-3"), (7, "0-3")]));

    // Every thread the token names has exited, and one born from them still carries the mask.
    let token = RollbackToken::CpuAffinityRestoreFile {
        path: "/nonexistent".into(),
        affected_tasks: 1,
        applied: applied.to_vec(),
    };
    let gone = Exits {
        all: true,
        exited: [me.as_u32()].into(),
        nothing_left: false,
    };
    let inherited =
        |post: &[(u32, &str)]| still_inherited(&token, Some(&before), Some(&snapshot(post)), &gone);
    assert!(inherited(&[(7, "3")]).is_some());
    assert!(inherited(&[(7, "0-3")]).is_none());
    assert!(inherited(&[]).is_none());
    // With the process alive and nothing read back, the exit of the named threads proves nothing.
    assert!(still_inherited(&token, Some(&before), None, &gone).is_some());
    assert!(still_inherited(&token, None, None, &gone).is_some());
}

/// A process whose threads could not be listed has not been shown to have exited, unless nothing of it is left.
#[test]
fn an_exit_is_not_taken_while_threads_of_a_live_process_cannot_be_listed() {
    use super::super::rollback::{Restoration, covering};

    assert!(matches!(
        covering(Restoration::Exited, false),
        Restoration::Unresolved(_)
    ));
    assert!(matches!(
        covering(Restoration::Exited, true),
        Restoration::Exited
    ));
}

/// Priorities are inherited and a cgroup move takes the whole process: named threads being gone is not an exit.
#[test]
fn a_nice_tokens_exit_needs_its_process_gone() {
    let root = tempfile::tempdir().unwrap();
    process(root.path(), 10, 100);
    let mut workers = token(&[(11, 100), (12, 100)]);
    if let RollbackToken::NiceRestore { records } = &mut workers {
        for record in records {
            record.identity = record.identity.take().map(|identity| TaskRestoreIdentity {
                process_pid: Some(stutter_core::ids::Pid::new(10)),
                process_starttime_ticks: Some(100),
                ..identity
            });
        }
    }
    let exits = token_exits(root.path(), &workers);
    assert!(exits.all);
    assert!(!exits.nothing_left, "process 10 lives");
    assert!(still_unproved(&workers, &exits));
    std::fs::remove_dir_all(root.path().join("10")).unwrap();
    let exits = token_exits(root.path(), &workers);
    assert!(exits.nothing_left);
    assert!(!still_unproved(&workers, &exits));
}

fn still_unproved(token: &RollbackToken, exits: &super::Exits) -> bool {
    super::super::rollback::still_inherited(token, None, None, exits).is_some()
}
