use stutter_core::ids::{Pid, Tid};

use super::*;
use crate::actions::NiceRestoreRecord;

fn stat(dir: &Path, id: u32, start: u64) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("stat"),
        format!("{id} (x) S 1 {}{start} 0\n", "0 ".repeat(17)),
    )
    .unwrap();
}

/// Thread 11 of process 10 was moved from nice 0 to -5.
fn token(applied: Option<i32>) -> RollbackToken {
    let identity = TaskRestoreIdentity::observed(11, Some(10), None, Some(200), None)
        .with_process_starttime(Some(100));
    let mut record = NiceRestoreRecord::new(identity, 0);
    record.applied_nice = applied;
    assert_eq!(record.tid, Tid::new(11));
    assert_eq!(Pid::new(10).as_u32(), 10);
    RollbackToken::NiceRestore {
        records: vec![record],
    }
}

fn process(threads: &[(u32, u64)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    stat(&root.path().join("10"), 10, 100);
    for &(tid, born) in threads {
        stat(
            &root.path().join("10/task").join(tid.to_string()),
            tid,
            born,
        );
    }
    root
}

fn reads(nice: i32) -> impl Fn(&Path, u32, &Setting) -> Option<Setting> {
    move |_, _, _| Some(Setting::Nice(nice))
}

#[test]
fn only_a_thread_born_while_the_change_held_and_holding_it_counts() {
    let token = token(Some(-5));
    let born_after = process(&[(10, 100), (12, 300)]);
    assert_eq!(
        inherited_with(born_after.path(), &token, reads(-5)),
        Inherited::Held(12)
    );
    assert_eq!(
        inherited_with(born_after.path(), &token, reads(0)),
        Inherited::Nothing
    );
    // Thread 10 is older than the changed thread, so the value it has did not come from the change.
    let older = process(&[(10, 100)]);
    assert_eq!(
        inherited_with(older.path(), &token, reads(-5)),
        Inherited::Nothing
    );
}

#[test]
fn a_process_that_is_gone_or_replaced_holds_nothing() {
    let token = token(Some(-5));
    let empty = tempfile::tempdir().unwrap();
    assert_eq!(
        inherited_with(empty.path(), &token, reads(-5)),
        Inherited::Nothing
    );
    stat(&empty.path().join("10"), 10, 999);
    stat(&empty.path().join("10/task/12"), 12, 999);
    assert_eq!(
        inherited_with(empty.path(), &token, reads(-5)),
        Inherited::Nothing
    );
}

#[test]
fn what_cannot_be_told_is_unknown() {
    let root = process(&[(12, 300)]);
    assert_eq!(
        inherited_with(root.path(), &token(None), reads(-5)),
        Inherited::Unknown
    );
    assert_eq!(
        inherited_with(root.path(), &token(Some(-5)), |_, _, _| None),
        Inherited::Unknown
    );
}

/// The production readers, on this process: a thread born after the named one has what the named one passed on.
#[test]
fn a_real_thread_born_later_is_read_as_holding_the_value() {
    use crate::actions::{CgroupRestoreRecord, restore_identity::process_starttime_at};
    let proc_root = Path::new("/proc");
    let pid = std::process::id();
    let own = std::fs::read_link("/proc/thread-self").unwrap();
    let tid: u32 = own.file_name().unwrap().to_str().unwrap().parse().unwrap();
    let born = start_ticks(&proc_root.join(tid.to_string()))
        .unwrap()
        .unwrap();
    let identity = TaskRestoreIdentity::observed(tid, Some(pid), None, Some(born), None)
        .with_process_starttime(process_starttime_at(proc_root, tid, Some(pid), born));
    let (stop, held) = std::sync::mpsc::channel::<()>();
    let later = std::thread::spawn(move || held.recv());

    let now = crate::actions::nice::read_current_nice(tid).unwrap();
    let mut nice = NiceRestoreRecord::new(identity.clone(), now - 1);
    nice.applied_nice = Some(now);
    let nice = RollbackToken::NiceRestore {
        records: vec![nice],
    };
    assert!(matches!(inherited(&nice), Inherited::Held(_)));

    let cgroup = std::fs::read_to_string("/proc/thread-self/cgroup").unwrap();
    let cgroup = cgroup.lines().find_map(|l| l.strip_prefix("0::")).unwrap();
    let moved =
        CgroupRestoreRecord::new(identity, "/elsewhere".into()).with_applied(cgroup.into(), 0);
    let moved = RollbackToken::CgroupRestore {
        records: vec![moved],
        cpuset: None,
        transaction: None,
    };
    assert!(matches!(inherited(&moved), Inherited::Held(_)));
    assert!(none_held(&moved).is_err());

    drop(stop);
    let _ = later.join();
}
