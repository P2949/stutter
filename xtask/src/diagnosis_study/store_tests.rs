//! The study's append-only logs: only an absent log is empty, and only a torn last line is dropped.
use std::fs;

use super::store::{append_ndjson, read_ndjson};

type Line = serde_json::Value;

#[test]
fn only_an_absent_log_is_empty_and_an_unreadable_or_interior_corrupt_one_is_an_error() {
    let guard = crate::evidence_bundle::tests::Dir::new("ndjson");
    let dir = guard.0.clone();
    assert!(
        read_ndjson::<Line>(&dir.join("absent.ndjson"))
            .expect("absent")
            .is_empty()
    );

    // A directory where the log should be is unreadable: it must not restart what already ran.
    let unreadable = dir.join("unreadable.ndjson");
    fs::create_dir(&unreadable).expect("dir");
    assert!(read_ndjson::<Line>(&unreadable).is_err());
    assert!(append_ndjson(&unreadable, &serde_json::json!({"a": 1})).is_err());
    assert!(unreadable.is_dir());

    // Corruption before the last complete line is an error, not a silently shorter history.
    let interior = dir.join("interior.ndjson");
    fs::write(&interior, "{\"a\":1}\n{garbage\n{\"a\":3}\n").expect("interior");
    let error = read_ndjson::<Line>(&interior).expect_err("interior corruption");
    assert!(format!("{error:#}").contains("parse"), "{error:#}");
    let before = fs::read(&interior).expect("read");
    assert!(read_ndjson::<Line>(&interior).is_err());
    assert_eq!(
        fs::read(&interior).expect("read"),
        before,
        "reading repairs nothing"
    );

    // A torn last line alone is dropped.
    let torn = dir.join("torn.ndjson");
    fs::write(&torn, "{\"a\":1}\n{\"a\":").expect("torn");
    assert_eq!(read_ndjson::<Line>(&torn).expect("torn tail").len(), 1);
}

#[test]
fn concurrent_appenders_each_keep_every_record_and_a_torn_tail_is_repaired_once() {
    let guard = crate::evidence_bundle::tests::Dir::new("ndjson-append");
    let path = guard.0.join("runs.ndjson");
    fs::write(&path, "{\"w\":9,\"n\":0}\n{\"torn\":").expect("torn tail");
    let workers: Vec<_> = (0..4)
        .map(|w| {
            let path = path.clone();
            std::thread::spawn(move || {
                for n in 0..25 {
                    append_ndjson(&path, &serde_json::json!({"w": w, "n": n})).expect("append");
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().expect("worker");
    }
    let records = read_ndjson::<Line>(&path).expect("every line parses");
    assert_eq!(records.len(), 101, "the intact record and all 100 appends");
    assert!(records.iter().all(|r| r.get("torn").is_none()));
}

#[test]
fn the_study_cpu_shares_no_core_with_housekeeping_or_the_interrupt() {
    use super::facts::choose_study_cpu;
    // CPU 0 pairs with 1 and the interrupt's CPU 2 with 3.
    assert_eq!(choose_study_cpu(&[0, 1, 2, 3, 4], &[0, 1, 2, 3]), Some(4));
    assert_eq!(choose_study_cpu(&[0, 1, 2, 3], &[0, 1, 2, 3]), None);
}

#[test]
fn a_busy_study_cpu_is_not_measured_on() {
    use super::facts::{cpu_jiffies, cpu_was_quiet};
    let stat = "cpu  9 0 9 9 9 0 0 0\ncpu1 100 0 0 900 0 0 0 0\ncpu10 0 0 0 5 0 0 0 0\n";
    assert_eq!(cpu_jiffies(stat, 1), Some((100, 1000)));
    assert_eq!(cpu_jiffies(stat, 2), None);
    assert!(cpu_was_quiet((100, 1000), (110, 1100)).is_ok());
    assert!(cpu_was_quiet((100, 1000), (150, 1100)).is_err());
    assert!(cpu_was_quiet((100, 1000), (100, 1000)).is_err());
}
