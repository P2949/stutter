use stutter_core::ids::Pid;

use super::*;
use crate::process_tree::TaskClass;

fn stat(root: &Path, pid: u32, parent: u32, start: u64) {
    let dir = root.join(pid.to_string());
    std::fs::create_dir_all(&dir).unwrap();
    let rest = vec!["0"; 17].join(" ");
    std::fs::write(
        dir.join("stat"),
        format!("{pid} (a) b) S {parent} {rest} {start} 0"),
    )
    .unwrap();
}

fn row(pid: u32, start: u64) -> IntervalRecord {
    IntervalRecord {
        process_pid: Some(pid),
        process_start_ticks: Some(start),
        class: TaskClass::Game,
        ..Default::default()
    }
}

#[test]
fn only_the_target_and_its_authenticated_descendants_are_members() {
    let proc_root = tempfile::tempdir().unwrap();
    let root = proc_root.path();
    let target = ChildTarget {
        pid: Pid::from(100),
        start_ticks: 50,
        uid: 1000,
    };
    stat(root, 100, 1, 50);
    stat(root, 200, 100, 60);
    stat(root, 300, 200, 70);
    // Not under the target; under a later holder of a pid; older than the parent it names.
    stat(root, 400, 1, 80);
    stat(root, 500, 400, 90);
    stat(root, 600, 100, 40);
    let mut membership = RowMembership::default();
    let mut admitted = |pid, start| {
        matches!(
            membership.admit(&row(pid, start), &target, root),
            Admission::Member(..)
        )
    };
    assert!(admitted(100, 50));
    assert!(admitted(200, 60));
    assert!(admitted(300, 70));
    assert!(!admitted(100, 49), "an earlier holder of the root's pid");
    assert!(!admitted(200, 61), "another process under the child's pid");
    assert!(!admitted(500, 90), "not a descendant");
    assert!(!admitted(600, 40), "older than the parent it names");
    assert!(!admitted(700, 10), "not running and never verified");
    // A verified member stays one after it has exited.
    std::fs::remove_dir_all(root.join("300")).unwrap();
    assert!(admitted(300, 70));
    membership.count(100, 50, 7);
    membership.count(200, 60, 3);
    assert_eq!((membership.target_rows, membership.descendant_rows), (1, 3));
    assert_eq!(
        (membership.stale_start_rows, membership.other_pid_rows),
        (1, 4)
    );
    assert_eq!(
        membership.record()["members"],
        serde_json::json!([
            {"pid": 100, "start_ticks": 50, "samples": 7},
            {"pid": 200, "start_ticks": 60, "samples": 3},
            {"pid": 300, "start_ticks": 70, "samples": 0},
        ])
    );
}
