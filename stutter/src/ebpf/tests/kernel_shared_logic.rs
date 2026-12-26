//! The counter and display identity code the BPF programs compile, run on the host.

use std::sync::atomic::{AtomicU32, Ordering};

#[path = "../../../../stutter-ebpf/src/counts_and_keys.rs"]
mod counts_and_keys;

use counts_and_keys::{
    KmsFlipKey, WaitDone, WaitStart, add_to_count, clamped_count, fill_display_identity, wait_done,
    wait_started,
};

#[test]
fn concurrent_increments_and_decrements_lose_nothing() {
    let slot = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for delta in [1, 1, 1, 1, u32::MAX, u32::MAX] {
            let slot = &slot;
            scope.spawn(move || {
                for _ in 0..20_000 {
                    add_to_count(slot.as_ptr(), delta);
                }
            });
        }
    });

    assert_eq!(slot.load(Ordering::Relaxed), 40_000);
}

#[test]
fn a_count_is_clamped_when_read_so_a_late_increment_still_cancels() {
    let slot = AtomicU32::new(0);
    add_to_count(slot.as_ptr(), u32::MAX);
    assert_eq!(clamped_count(slot.load(Ordering::Relaxed)), 0);

    // Clamping the stored value instead would leave one here.
    add_to_count(slot.as_ptr(), 1);
    assert_eq!(slot.load(Ordering::Relaxed), 0);
}

fn identity(card: (bool, u32), crtc: (bool, u32), pipe: (bool, u32)) -> Option<KmsFlipKey> {
    let mut key = KmsFlipKey {
        has_crtc: 0,
        provider: 0,
        card_minor_known: 0,
        card_minor: 0,
        crtc_id: 0,
        pipe: 0,
    };
    fill_display_identity(&mut key, 1, card, crtc, pipe).then_some(key)
}

#[test]
fn index_zero_names_a_display_and_an_unknown_card_is_not_card_zero() {
    let absent = (false, 0);
    let zero = (true, 0);

    assert!(identity(absent, absent, absent).is_none());
    assert_eq!(identity(absent, zero, absent).unwrap().has_crtc, 1);
    assert!(identity(absent, absent, zero).is_some());

    let unknown = identity(absent, zero, absent).unwrap();
    let card_zero = identity(zero, zero, absent).unwrap();
    assert_eq!(unknown.card_minor, card_zero.card_minor);
    assert_ne!(unknown.card_minor_known, card_zero.card_minor_known);
}

/// The fence waiter count as the programs keep it, with the maps played by ordinary collections.
#[derive(Default)]
struct Waiters {
    starts: std::collections::HashSet<u32>,
    count: Option<u32>,
}

impl Waiters {
    fn start(&mut self, tid: u32) -> bool {
        match wait_started(self.starts.contains(&tid), self.count.unwrap_or(0)) {
            WaitStart::Ambiguous => false,
            WaitStart::Waiting(waiters) => {
                self.count = Some(waiters);
                self.starts.insert(tid);
                true
            }
        }
    }

    fn done(&mut self, tid: u32) -> Option<WaitDone> {
        self.starts.remove(&tid).then(|| {
            let outcome = wait_done(self.count);
            self.count = match outcome {
                WaitDone::Others(waiters) => Some(waiters),
                WaitDone::Last | WaitDone::CountLost => None,
            };
            outcome
        })
    }
}

#[test]
fn two_waiters_keep_the_signal_until_both_are_done() {
    let mut fence = Waiters::default();
    assert!(fence.start(1) && fence.start(2));

    assert_eq!(fence.done(1), Some(WaitDone::Others(1)));
    assert_eq!(fence.done(2), Some(WaitDone::Last));
    assert_eq!(fence.count, None);
}

#[test]
fn a_second_start_by_one_thread_is_ambiguous_and_not_counted_twice() {
    let mut fence = Waiters::default();
    assert!(fence.start(1));

    assert!(!fence.start(1));
    assert_eq!(fence.done(1), Some(WaitDone::Last));
}

#[test]
fn a_missing_start_a_dead_waiter_and_an_evicted_count_are_told_apart() {
    let mut fence = Waiters::default();
    // A done whose start was never seen leaves the count alone.
    assert!(fence.start(1));
    assert_eq!(fence.done(9), None);
    assert_eq!(fence.count, Some(1));

    // A thread that dies waiting keeps the fence counted until the LRU map evicts it.
    assert!(fence.start(2));
    assert_eq!(fence.done(2), Some(WaitDone::Others(1)));

    fence.count = None;
    assert_eq!(fence.done(1), Some(WaitDone::CountLost));
}

#[test]
fn the_waiter_count_saturates_instead_of_wrapping() {
    assert_eq!(wait_started(false, u32::MAX), WaitStart::Waiting(u32::MAX));
}
