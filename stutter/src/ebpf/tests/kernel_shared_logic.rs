//! The counter and display identity code the BPF programs compile, run on the host.

use std::sync::atomic::{AtomicU32, Ordering};

#[path = "../../../../stutter-ebpf/src/counts_and_keys.rs"]
mod counts_and_keys;

use counts_and_keys::{
    AMBIGUOUS_QUEUER, FOREIGN_QUEUER, InFlight, Issued, KmsFlipKey, Queued, QueuedKey,
    QueuedRequests, WaitDone, WaitStart, add_to_count, block_request_key, clamped_count,
    complete_in_flight, fill_display_identity, issue_in_flight, measured_thread, queued_key,
    record_queued, take_queued, terminated_rwbs, wait_done, wait_started,
};

/// The queued-submitter map as the kernel holds it.
#[derive(Default)]
struct QueuedModel(std::collections::HashMap<QueuedKey, u64>);

impl QueuedRequests for QueuedModel {
    fn insert_new(&mut self, key: &QueuedKey, value: u64) -> bool {
        let vacant = !self.0.contains_key(key);
        if vacant {
            self.0.insert(*key, value);
        }
        vacant
    }

    fn get(&self, key: &QueuedKey) -> Option<u64> {
        self.0.get(key).copied()
    }

    fn replace(&mut self, key: &QueuedKey, value: u64) -> bool {
        self.0.insert(*key, value);
        true
    }

    fn remove(&mut self, key: &QueuedKey) {
        self.0.remove(key);
    }
}

impl QueuedModel {
    fn take(&mut self, dev: u32, sector: u64) -> Option<u32> {
        take_queued(self, &queued_key(sector, dev, None))
    }
}

#[test]
fn equal_sectors_of_two_disks_keep_their_own_submitters() {
    let (first_disk, second_disk) = (8 << 20, (8 << 20) | 16);
    let (first_partition, second_partition) = (first_disk | 1, second_disk | 1);
    let mut queued = QueuedModel::default();
    // A target thread on one disk, a foreign one on the other, at the same sector.
    for (partition, disk, queuer) in [
        (first_partition, first_disk, 41),
        (second_partition, second_disk, FOREIGN_QUEUER),
    ] {
        let key = queued_key(2_048, partition, Some(disk));
        assert_eq!(record_queued(&mut queued, &key, queuer), Queued::Recorded);
    }

    // Issued in the other order, under the whole disks the request tracepoints name.
    assert_eq!(measured_thread(queued.take(second_disk, 2_048)), None);
    assert_eq!(measured_thread(queued.take(first_disk, 2_048)), Some(41));
}

#[test]
fn a_place_queued_twice_before_issue_measures_neither_request() {
    let disk = 8 << 20;
    for (first, second) in [(41, FOREIGN_QUEUER), (FOREIGN_QUEUER, 41), (41, 42)] {
        let mut queued = QueuedModel::default();
        let key = queued_key(64, disk, None);
        assert_eq!(record_queued(&mut queued, &key, first), Queued::Recorded);
        assert_eq!(record_queued(&mut queued, &key, second), Queued::Ambiguous);

        assert_eq!(measured_thread(queued.take(disk, 64)), None);
        assert_eq!(measured_thread(queued.take(disk, 64)), None);
        // The place is usable again afterwards.
        assert_eq!(record_queued(&mut queued, &key, 43), Queued::Recorded);
        assert_eq!(measured_thread(queued.take(disk, 64)), Some(43));
    }
}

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

/// Rows of a capture of four direct readers on a one-slot disk (6.18.69 guest): thread, event and
/// start sector.
fn block_rows(capture: &str) -> Vec<(u32, &str, u64)> {
    capture
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let (task, rest) = line.split_once('[').expect("cpu column");
            let tid = task.trim().rsplit('-').next().unwrap().parse().unwrap();
            let (_, event) = rest.split_once(": block_").expect("event");
            let (kind, fields) = event.split_once(':').unwrap();
            let (before_size, _) = fields.split_once(" + ").unwrap();
            let sector = before_size.rsplit(' ').next().unwrap().parse().unwrap();
            (tid, kind, sector)
        })
        .collect()
}

#[test]
fn a_request_is_measured_for_the_thread_that_submitted_it_whoever_issues_it() {
    for (capture, first_reader) in [
        (
            include_str!("../../../tests/fixtures/block_io/none_contended_6_18_69.trace"),
            213,
        ),
        (
            include_str!("../../../tests/fixtures/block_io/mq_deadline_contended_6_18_69.trace"),
            221,
        ),
    ] {
        let readers = first_reader..first_reader + 4;
        let mut queued = QueuedModel::default();
        let (mut measured, mut issued_by_submitter, mut issued_by_worker) = (0, 0, 0);
        for (tid, kind, sector) in block_rows(capture) {
            match kind {
                "getrq" => {
                    let queuer = if readers.contains(&tid) {
                        tid
                    } else {
                        FOREIGN_QUEUER
                    };
                    let key = queued_key(sector, 8 << 20, None);
                    assert_eq!(record_queued(&mut queued, &key, queuer), Queued::Recorded);
                }
                "rq_issue" => {
                    if let Some(owner) = measured_thread(queued.take(8 << 20, sector)) {
                        assert!(readers.contains(&owner), "{owner} is not a reader");
                        measured += 1;
                        issued_by_submitter += usize::from(owner == tid);
                        issued_by_worker += usize::from(!readers.contains(&tid));
                    }
                }
                _ => {}
            }
        }

        assert_eq!(measured, 32);
        // Most requests are issued by another thread than the one that submitted them.
        assert!(issued_by_worker > 16, "{issued_by_worker}");
        assert!(issued_by_submitter < 16, "{issued_by_submitter}");
    }
}

#[test]
fn a_request_with_a_foreign_or_unknown_submitter_is_not_measured() {
    assert_eq!(measured_thread(Some(FOREIGN_QUEUER)), None);
    assert_eq!(measured_thread(None), None);
    assert_eq!(measured_thread(Some(221)), Some(221));
}

#[test]
fn a_partial_completion_does_not_end_a_request_under_another_size() {
    let issued = block_request_key(4608, 0x800000, 64, 0);
    for completed_sectors in [0, 52, 12] {
        let sector = if completed_sectors == 12 { 4660 } else { 4608 };
        assert_ne!(
            block_request_key(sector, 0x800000, completed_sectors, 0),
            issued
        );
    }
}

#[test]
fn the_captured_medium_error_completes_the_issued_size_exactly_once() {
    let capture = include_str!("../../../tests/fixtures/block_io/medium_error_6_18_69.trace");
    let completions: Vec<&str> = capture
        .lines()
        .filter_map(|line| line.split_once("block_rq_complete: 8,0 RS () 4608 + "))
        .map(|(_, rest)| rest.split_whitespace().next().unwrap())
        .collect();

    assert_eq!(completions, ["0", "64"]);
}

#[test]
fn bytes_left_after_the_flags_terminator_do_not_change_a_request_key() {
    assert_eq!(terminated_rwbs(*b"RS\0stale"), *b"RS\0\0\0\0\0\0");
    assert_eq!(terminated_rwbs(*b"RS\0\0\0\0\0\0"), *b"RS\0\0\0\0\0\0");
    assert_eq!(terminated_rwbs(*b"\0garbage"), [0; 8]);
    assert_eq!(terminated_rwbs(*b"FWFSMAEX"), *b"FWFSMAEX");
}

#[test]
fn a_refused_insert_at_an_empty_place_is_a_failure_and_measures_nothing() {
    /// A map that takes nothing, as one does when the kernel refuses the insert.
    struct Refusing;
    impl QueuedRequests for Refusing {
        fn insert_new(&mut self, _: &QueuedKey, _: u64) -> bool {
            false
        }
        fn get(&self, _: &QueuedKey) -> Option<u64> {
            None
        }
        fn replace(&mut self, _: &QueuedKey, _: u64) -> bool {
            false
        }
        fn remove(&mut self, _: &QueuedKey) {}
    }

    let key = queued_key(64, 8 << 20, None);
    assert_eq!(record_queued(&mut Refusing, &key, 41), Queued::Failed);
}

#[test]
fn a_request_whose_start_moved_after_it_was_queued_is_not_measured() {
    // A front merge lowers a request's start sector, so its issue finds no record where it now starts.
    let disk = 8 << 20;
    let mut queued = QueuedModel::default();
    record_queued(&mut queued, &queued_key(72, disk, None), 41);

    assert_eq!(measured_thread(queued.take(disk, 64)), None);
}

const DISK: u32 = 8 << 20;

fn queue(queued: &mut QueuedModel, queuer: u32) -> Queued {
    record_queued(queued, &queued_key(64, DISK, None), queuer)
}

#[test]
fn an_ambiguous_place_stays_so_until_every_pending_request_has_left() {
    // Foreign A and B allocate, A issues, target C allocates, then B issues: B must not be taken for C.
    let mut queued = QueuedModel::default();
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Recorded);
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Ambiguous);
    assert_eq!(queued.take(DISK, 64), Some(AMBIGUOUS_QUEUER));
    assert_eq!(queue(&mut queued, 213), Queued::Ambiguous);
    for _ in 0..2 {
        assert_eq!(measured_thread(queued.take(DISK, 64)), None);
    }
    assert_eq!(queued.take(DISK, 64), None);
    assert_eq!(queue(&mut queued, 213), Queued::Recorded);
    assert_eq!(measured_thread(queued.take(DISK, 64)), Some(213));
}

#[test]
fn a_merged_request_leaves_nothing_and_a_requeued_one_cannot_take_a_later_owner() {
    let mut queued = QueuedModel::default();
    queue(&mut queued, FOREIGN_QUEUER);
    // Merged away before issue: the program takes it as an issue would.
    queued.take(DISK, 64);
    assert_eq!(queue(&mut queued, 213), Queued::Recorded);
    assert_eq!(measured_thread(queued.take(DISK, 64)), Some(213));

    // Issued, requeued, and only then a target allocates at the same place.
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Recorded);
    assert_eq!(queue(&mut queued, 213), Queued::Ambiguous);
    assert_eq!(measured_thread(queued.take(DISK, 64)), None);
    assert_eq!(measured_thread(queued.take(DISK, 64)), None);
}

/// The start and shared-key maps, refusing every insert when `full`.
#[derive(Default)]
struct FlightModel {
    starts: std::collections::HashMap<u64, u32>,
    others: std::collections::HashMap<u64, u32>,
    full: bool,
}

impl InFlight for FlightModel {
    type Start = u32;

    fn start(&self, key: u64) -> Option<u32> {
        self.starts.get(&key).copied()
    }

    fn put_start(&mut self, key: u64, start: u32) -> bool {
        !self.full && {
            self.starts.insert(key, start);
            true
        }
    }

    fn drop_start(&mut self, key: u64) {
        self.starts.remove(&key);
    }

    fn others(&self, key: u64) -> u32 {
        self.others.get(&key).copied().unwrap_or(0)
    }

    fn set_others(&mut self, key: u64, others: u32) -> bool {
        if others == 0 {
            self.others.remove(&key);
        } else if self.full {
            return false;
        } else {
            self.others.insert(key, others);
        }
        true
    }
}

#[test]
fn identical_keys_in_flight_give_no_completion_to_a_measured_request() {
    let foreign = None;
    // In either issue order, whichever completes first; and two target threads alike.
    for (first, second, first_outcome, second_outcome) in [
        (Some(213), foreign, Issued::Tracked, Issued::Collided),
        (foreign, Some(213), Issued::Untracked, Issued::Collided),
        (Some(213), Some(214), Issued::Tracked, Issued::Collided),
        (foreign, foreign, Issued::Untracked, Issued::Untracked),
    ] {
        let mut flight = FlightModel::default();
        assert_eq!(issue_in_flight(&mut flight, 7, first), first_outcome);
        assert_eq!(issue_in_flight(&mut flight, 7, second), second_outcome);
        // A third of the same key, issued while both are out, is no more identifiable.
        assert_ne!(issue_in_flight(&mut flight, 7, Some(215)), Issued::Tracked);
        for _ in 0..3 {
            assert_eq!(complete_in_flight(&mut flight, 7), None);
        }
        assert!(flight.starts.is_empty() && flight.others.is_empty());
        assert_eq!(issue_in_flight(&mut flight, 7, Some(216)), Issued::Tracked);
        assert_eq!(complete_in_flight(&mut flight, 7), Some(216));
    }
}

#[test]
fn a_refused_insert_at_issue_measures_nothing() {
    let mut flight = FlightModel {
        full: true,
        ..Default::default()
    };
    assert_eq!(issue_in_flight(&mut flight, 7, Some(213)), Issued::Failed);
    assert_eq!(issue_in_flight(&mut flight, 7, None), Issued::Failed);
    assert_eq!(complete_in_flight(&mut flight, 7), None);
}
