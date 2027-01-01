//! What the sealed cooldown snapshot counts, and that the first one sealed stands.

use super::*;

const SECOND: u128 = 1_000_000_000;

#[test]
fn the_controller_s_and_held_cooldowns_are_rounded_up_and_over_ones_are_gone() {
    let now = 100 * SECOND;
    let mut memory = CandidateMemory {
        held_until_unix_nanos: Some(now + 1),
        ..Default::default()
    };
    let snapshot = CooldownSnapshot::of(Some(now + 90 * SECOND), &memory, now);
    assert_eq!(snapshot.captured_unix_seconds, 100);
    assert_eq!(snapshot.controller_remaining_seconds, Some(90));
    assert_eq!(snapshot.held_remaining_seconds, Some(1));
    assert_eq!(snapshot.actions_cooling, 0);
    assert_eq!(snapshot.longest_action_remaining_seconds, None);
    memory.held_until_unix_nanos = Some(now);
    let snapshot = CooldownSnapshot::of(Some(now - 1), &memory, now);
    assert_eq!(snapshot.controller_remaining_seconds, None);
    assert_eq!(snapshot.held_remaining_seconds, None);
}

#[test]
fn a_resumed_finalization_keeps_the_first_sealed_snapshot() {
    let root = tempfile::tempdir().unwrap();
    let dir = std::fs::File::open(root.path()).unwrap();
    let uid = crate::syscall::geteuid();
    assert_eq!(sealed(&dir, uid), None);
    let first = CooldownSnapshot::of(Some(50 * SECOND), &CandidateMemory::default(), 0);
    seal(&dir, &first).unwrap();
    let later = CooldownSnapshot::of(None, &CandidateMemory::default(), 60 * SECOND);
    seal(&dir, &later).unwrap();
    assert_eq!(sealed(&dir, uid), Some(first));
}
