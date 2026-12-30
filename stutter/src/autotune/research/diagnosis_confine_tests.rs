use std::process::{Command, Stdio};

use super::*;

/// Two threads per core: 0/4, 1/5, 2/6, 3/7.
fn siblings(cpu: u32) -> Vec<u32> {
    vec![cpu % 4, cpu % 4 + 4]
}

#[test]
fn the_competitors_get_whole_cores_never_more_than_half() {
    let game: Vec<u32> = (0..8).collect();
    assert_eq!(
        split(&game, &siblings, 4),
        Some((vec![0, 1, 4, 5], vec![2, 3, 6, 7]))
    );
    assert_eq!(
        split(&game, &siblings, 1),
        Some((vec![0, 1, 2, 4, 5, 6], vec![3, 7]))
    );
    assert_eq!(split(&[0, 4], &siblings, 4), None);
    assert_eq!(split(&game, &|_| Vec::new(), 4), None);
}

fn allowed(pid: u32) -> Vec<u32> {
    threads_of(Path::new("/proc"), pid).unwrap()[0].cpus.clone()
}

struct Child(std::process::Child);

impl Drop for Child {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sleeper() -> Child {
    Child(
        Command::new("sleep")
            .arg("30")
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    )
}

/// A real child of this test, confined to one of its own CPUs and given back.
#[test]
fn a_confined_process_gets_its_mask_back_when_the_value_is_dropped_or_its_record_is_found() {
    let child = sleeper();
    let pid = child.0.id();
    let before = allowed(pid);
    let one = [before[0]];
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join(RECORD_FILE);
    let proc_root = Path::new("/proc");

    let held = Confinement::apply(proc_root, pid, &one, &record, set_cpus).unwrap();
    assert_eq!(allowed(pid), one);
    assert!(record.exists());
    // A second confinement never overwrites the first one's record.
    assert_eq!(
        Confinement::apply(proc_root, pid, &one, &record, set_cpus).err(),
        Some("ConfinementNotRecorded")
    );
    drop(held);
    assert_eq!(allowed(pid), before);
    assert!(!record.exists());

    // A killed driver drops nothing: the record alone gives the mask back.
    let held = Confinement::apply(proc_root, pid, &one, &record, set_cpus).unwrap();
    std::mem::forget(held);
    assert!(restore(proc_root, &record, set_cpus));
    assert_eq!(allowed(pid), before);
    assert!(!record.exists());
}

#[test]
fn a_refused_move_leaves_the_game_as_it_was_and_keeps_the_record_until_it_is_given_back() {
    let child = sleeper();
    let pid = child.0.id();
    let before = allowed(pid);
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join(RECORD_FILE);
    let refuse: SetCpus = |_, _| false;
    assert_eq!(
        Confinement::apply(Path::new("/proc"), pid, &before[..1], &record, refuse).err(),
        Some("ConfinementRefused")
    );
    assert!(
        record.exists(),
        "a restore that was refused keeps the record"
    );
    assert!(restore(Path::new("/proc"), &record, set_cpus));
    assert_eq!(allowed(pid), before);
}
