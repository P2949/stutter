//! The counter and display identity code the BPF programs compile, run on the host.

use std::sync::atomic::{AtomicU32, Ordering};

#[path = "../../../../stutter-ebpf/src/counts_and_keys.rs"]
mod counts_and_keys;

use counts_and_keys::{
    AMBIGUOUS_QUEUER, Completed, FOREIGN_QUEUER, IoStart, KmsFlipKey, Queued, QueuedKey,
    QueuedRequests, WaitDone, WaitStart, add_to_count, clamped_count, complete_in_flight,
    fill_display_identity, front_merged, issue_in_flight, issued_queuer, measured_thread,
    queued_key, record_allocated, record_queued, requeued, take_queued, terminated_rwbs, wait_done,
    wait_started,
};

#[path = "block_model.rs"]
mod block_model;

use block_model::{FlightModel, QueuedModel};

impl QueuedModel {
    fn take(&mut self, dev: u32, sector: u64) -> Option<u32> {
        take_queued(self, &queued_key(sector, dev))
    }
}

#[test]
fn equal_sectors_of_two_disks_keep_their_own_submitters() {
    let (first_disk, second_disk) = (8 << 20, (8 << 20) | 16);
    let mut queued = QueuedModel::default();
    // A target thread on one disk, a foreign one on the other, at the same sector.
    for (disk, queuer) in [(first_disk, 41), (second_disk, FOREIGN_QUEUER)] {
        let key = queued_key(2_048, disk);
        assert_eq!(record_queued(&mut queued, &key, queuer), Queued::Recorded);
    }

    // Issued in the other order.
    assert_eq!(measured_thread(queued.take(second_disk, 2_048)), None);
    assert_eq!(measured_thread(queued.take(first_disk, 2_048)), Some(41));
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
                    let key = queued_key(sector, 8 << 20);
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
fn a_front_merge_moves_the_submitter_to_the_new_start() {
    let mut queued = QueuedModel::default();
    record_queued(&mut queued, &queued_key(72, DISK), 41);
    // A bio of eight sectors merges in front.
    assert_eq!(front_merged(&mut queued, DISK, 64, 8), Queued::Recorded);
    assert_eq!(measured_thread(queued.take(DISK, 64)), Some(41));
    // Nothing is left at the old start for a request that is allocated nowhere, such as a clone.
    assert_eq!(queued.take(DISK, 72), None);
}

/// A52-05 review: the counterexample. The record left at the old start was taken by the next request issued there.
#[test]
fn a_record_left_by_a_front_merge_never_credits_a_later_request() {
    let mut queued = QueuedModel::default();
    record_queued(&mut queued, &queued_key(72, DISK), 41);
    front_merged(&mut queued, DISK, 64, 8);
    // A foreign request is allocated where the merged one used to start.
    assert_eq!(
        record_queued(&mut queued, &queued_key(72, DISK), FOREIGN_QUEUER),
        Queued::Recorded
    );
    assert_eq!(measured_thread(queued.take(DISK, 72)), None);
}

#[test]
fn a_front_merged_request_without_a_record_takes_none_that_was_left_there() {
    let mut queued = QueuedModel::default();
    record_queued(&mut queued, &queued_key(64, DISK), 41);
    // The merged request was allocated before the programs were attached.
    assert_eq!(front_merged(&mut queued, DISK, 64, 8), Queued::Ambiguous);
    assert_eq!(measured_thread(queued.take(DISK, 64)), None);

    let mut queued = QueuedModel::default();
    assert_eq!(front_merged(&mut queued, DISK, 64, 8), Queued::Recorded);
    assert_eq!(measured_thread(queued.take(DISK, 64)), None);
}

#[test]
fn a_requeued_request_does_not_meet_its_own_first_issue() {
    let (mut queued, mut flight) = (QueuedModel::default(), FlightModel::default());
    assert!(issue_in_flight(&mut flight, 9, start(41, 8)));
    let place = queued_key(64, DISK);
    assert_eq!(
        requeued(&mut queued, &mut flight, &place, 8, Some(9)),
        Some(Queued::Recorded)
    );
    assert_eq!(measured_thread(queued.take(DISK, 64)), None);
    assert!(issue_in_flight(&mut flight, 9, start(FOREIGN_QUEUER, 8)));
    assert!(flight.shared.marks.is_empty());
}

#[test]
fn a_request_put_back_before_it_issued_keeps_its_own_record() {
    let (mut queued, mut flight) = (QueuedModel::default(), FlightModel::default());
    let place = queued_key(64, DISK);
    assert_eq!(queue(&mut queued, 213), Queued::Recorded);
    assert_eq!(requeued(&mut queued, &mut flight, &place, 8, Some(9)), None);
    assert!(queued.shared.marks.is_empty());
    assert_eq!(issued(&mut queued), Some(213));
}

#[test]
fn a_request_without_sectors_records_nothing_and_takes_nothing() {
    let mut queued = QueuedModel::default();
    let key = queued_key(0, DISK);
    assert_eq!(record_allocated(&mut queued, &key, 0, 41), None);
    assert!(queued.records.is_empty());

    assert_eq!(
        record_allocated(&mut queued, &key, 8, 41),
        Some(Queued::Recorded)
    );
    // A flush is issued naming the same sector.
    assert_eq!(issued_queuer(&mut queued, &key, Some(0)), None);
    assert_eq!(issued_queuer(&mut queued, &key, Some(8)), Some(41));
}

const DISK: u32 = 8 << 20;

fn queue(queued: &mut QueuedModel, queuer: u32) -> Queued {
    record_queued(queued, &queued_key(64, DISK), queuer)
}

fn issued(queued: &mut QueuedModel) -> Option<u32> {
    measured_thread(queued.take(DISK, 64))
}

#[test]
fn a_place_two_requests_have_met_at_is_never_measured_again() {
    for (first, second) in [(41, FOREIGN_QUEUER), (FOREIGN_QUEUER, 41), (41, 42)] {
        let mut queued = QueuedModel::default();
        assert_eq!(queue(&mut queued, first), Queued::Recorded);
        assert_eq!(queue(&mut queued, second), Queued::Ambiguous);
        assert_eq!(queued.take(DISK, 64), Some(AMBIGUOUS_QUEUER));
        assert_eq!(issued(&mut queued), None);
        // Which of the two is still to issue is never known.
        assert_eq!(queue(&mut queued, 43), Queued::Recorded);
        assert_eq!(issued(&mut queued), None);
        // Another place is not affected.
        let other = queued_key(128, DISK);
        assert_eq!(record_queued(&mut queued, &other, 43), Queued::Recorded);
        assert_eq!(measured_thread(queued.take(DISK, 128)), Some(43));
    }
}

/// A52-05: the counterexample. A foreign record is lost to the capacity of the map, a target queues at the same
/// place, and the foreign request issues first.
#[test]
fn a_record_refused_by_a_full_map_never_takes_a_later_owner() {
    let mut queued = QueuedModel {
        capacity: 1,
        ..Default::default()
    };
    let elsewhere = queued_key(8, DISK);
    assert_eq!(record_queued(&mut queued, &elsewhere, 7), Queued::Recorded);
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Failed);
    assert_eq!(measured_thread(queued.take(DISK, 8)), Some(7));
    // There is room again. The target's record is stored, and the foreign request issues.
    assert_eq!(queue(&mut queued, 213), Queued::Recorded);
    assert_eq!(issued(&mut queued), None);
    assert_eq!(issued(&mut queued), None);
}

#[test]
fn a_mark_that_cannot_be_stored_stops_all_measurement() {
    let mut queued = QueuedModel {
        capacity: 0,
        ..Default::default()
    };
    queued.shared.capacity = 0;
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Failed);
    queued.capacity = usize::MAX;
    let elsewhere = queued_key(4_096, DISK);
    assert_eq!(
        record_queued(&mut queued, &elsewhere, 213),
        Queued::Recorded
    );
    assert_eq!(measured_thread(queued.take(DISK, 4_096)), None);
}

#[test]
fn an_issue_between_the_refused_insert_and_its_mark_takes_only_its_own_record() {
    // A target is queued; a second request is refused at the same place and, before it has marked the place, the
    // first issues. The first is credited with itself, and the second cannot issue before its mark.
    let mut queued = QueuedModel::default();
    queue(&mut queued, 213);
    let key = queued_key(64, DISK);
    assert!(!block_model_insert(&mut queued, &key));
    assert_eq!(issued(&mut queued), Some(213));
    assert_eq!(record_queued(&mut queued, &key, 214), Queued::Recorded);
}

fn block_model_insert(queued: &mut QueuedModel, key: &QueuedKey) -> bool {
    QueuedRequests::insert_new(queued, key, FOREIGN_QUEUER)
}

#[test]
fn a_merged_request_leaves_nothing_and_a_requeued_one_cannot_take_a_later_owner() {
    let mut queued = QueuedModel::default();
    queue(&mut queued, FOREIGN_QUEUER);
    // Merged away before issue: the program takes it as an issue would.
    queued.take(DISK, 64);
    assert_eq!(queue(&mut queued, 213), Queued::Recorded);
    assert_eq!(issued(&mut queued), Some(213));

    // Issued, requeued, and only then a target allocates at the same place.
    assert_eq!(queue(&mut queued, FOREIGN_QUEUER), Queued::Recorded);
    assert_eq!(queue(&mut queued, 213), Queued::Ambiguous);
    assert_eq!(issued(&mut queued), None);
    assert_eq!(issued(&mut queued), None);
}

fn start(tid: u32, nr_sector: u32) -> IoStart {
    IoStart {
        ts: 1,
        tid,
        nr_sector,
    }
}

#[test]
fn identical_keys_in_flight_give_no_completion_to_a_measured_request() {
    for (first, second) in [
        (213, FOREIGN_QUEUER),
        (FOREIGN_QUEUER, 213),
        (213, 214),
        (FOREIGN_QUEUER, FOREIGN_QUEUER),
    ] {
        let mut flight = FlightModel::default();
        assert!(issue_in_flight(&mut flight, 7, start(first, 8)));
        assert!(issue_in_flight(&mut flight, 7, start(second, 8)));
        for _ in 0..3 {
            assert!(!matches!(
                complete_in_flight(&mut flight, 7, 8, 9, false),
                Completed::Measured(_)
            ));
        }
        // The key is never trusted again.
        assert!(issue_in_flight(&mut flight, 7, start(216, 8)));
        assert_eq!(
            complete_in_flight(&mut flight, 7, 8, 9, false),
            Completed::Refused
        );
    }
}

#[test]
fn a_partial_completion_is_followed_to_where_the_rest_starts() {
    let mut flight = FlightModel::default();
    issue_in_flight(&mut flight, 1, start(213, 64));
    // Nothing done, then part of it, then the rest.
    assert_eq!(
        complete_in_flight(&mut flight, 1, 0, 1, false),
        Completed::Nothing
    );
    assert_eq!(
        complete_in_flight(&mut flight, 1, 52, 2, false),
        Completed::Nothing
    );
    assert_eq!(
        complete_in_flight(&mut flight, 2, 12, 3, false),
        Completed::Measured(start(213, 12))
    );
    assert!(flight.starts.is_empty() && flight.shared.marks.is_empty());

    // The rest of a foreign request lands where a target's is in flight.
    issue_in_flight(&mut flight, 5, start(214, 8));
    issue_in_flight(&mut flight, 4, start(FOREIGN_QUEUER, 16));
    assert_eq!(
        complete_in_flight(&mut flight, 4, 8, 5, false),
        Completed::Nothing
    );
    assert_eq!(
        complete_in_flight(&mut flight, 5, 8, 6, false),
        Completed::Refused
    );

    // More done than is left is another request's completion.
    issue_in_flight(&mut flight, 8, start(213, 8));
    assert_eq!(
        complete_in_flight(&mut flight, 8, 16, 9, false),
        Completed::Refused
    );
}

/// A52-05 review: what was left of a request whose start was lost took the start of the next one issued there.
#[test]
fn the_rest_of_a_request_that_cannot_be_followed_takes_no_later_start() {
    // No start at all under the key, then part of the request done.
    let mut flight = FlightModel::default();
    assert_eq!(
        complete_in_flight(&mut flight, 1, 52, 2, false),
        Completed::Nothing
    );
    issue_in_flight(&mut flight, 2, start(213, 12));
    assert_eq!(
        complete_in_flight(&mut flight, 2, 12, 3, false),
        Completed::Refused
    );

    // Two requests met under the key.
    let mut flight = FlightModel::default();
    issue_in_flight(&mut flight, 1, start(214, 64));
    issue_in_flight(&mut flight, 1, start(FOREIGN_QUEUER, 64));
    assert_eq!(
        complete_in_flight(&mut flight, 1, 52, 2, false),
        Completed::Refused
    );
    issue_in_flight(&mut flight, 2, start(213, 12));
    assert_eq!(
        complete_in_flight(&mut flight, 2, 12, 3, false),
        Completed::Refused
    );

    // A failed completion, which may name a request that was never issued, measures nothing.
    let mut flight = FlightModel::default();
    issue_in_flight(&mut flight, 1, start(213, 8));
    assert_eq!(
        complete_in_flight(&mut flight, 1, 8, 2, true),
        Completed::Refused
    );
}

/// Review of A52-05: one collision marked the next sector, whose refusal marked the one after, down the whole stream.
#[test]
fn a_refusal_does_not_spread_to_the_requests_that_follow() {
    let mut flight = FlightModel::default();
    issue_in_flight(&mut flight, 1, start(214, 8));
    issue_in_flight(&mut flight, 1, start(FOREIGN_QUEUER, 8));
    assert_eq!(
        complete_in_flight(&mut flight, 1, 8, 2, false),
        Completed::Refused
    );
    for key in 2..6 {
        issue_in_flight(&mut flight, key, start(213, 8));
        assert_eq!(
            complete_in_flight(&mut flight, key, 8, key + 1, false),
            Completed::Measured(start(213, 8)),
            "{key}"
        );
    }
    // A flush's second completion, of nothing, marks nothing.
    let marks = flight.shared.marks.len();
    complete_in_flight(&mut flight, 7, 0, 7, false);
    assert_eq!(flight.shared.marks.len(), marks);
}

/// A request that failed without being issued takes another's start: that key is not trusted again.
#[test]
fn a_failed_completion_contests_its_own_key() {
    let mut flight = FlightModel::default();
    issue_in_flight(&mut flight, 1, start(214, 8));
    complete_in_flight(&mut flight, 1, 8, 2, true);
    issue_in_flight(&mut flight, 1, start(213, 8));
    assert_eq!(
        complete_in_flight(&mut flight, 1, 8, 2, false),
        Completed::Refused
    );
}

#[test]
fn a_refused_start_marks_its_key_so_that_its_completion_takes_no_other() {
    let mut flight = FlightModel {
        full: true,
        ..Default::default()
    };
    // Marked, and reported as not kept: the loss is counted.
    assert!(!issue_in_flight(&mut flight, 7, start(FOREIGN_QUEUER, 8)));
    flight.full = false;
    issue_in_flight(&mut flight, 7, start(213, 8));
    assert_eq!(
        complete_in_flight(&mut flight, 7, 8, 9, false),
        Completed::Refused
    );
    flight.full = true;
    flight.shared.capacity = 0;
    flight.shared.marks.clear();
    assert!(!issue_in_flight(&mut flight, 11, start(213, 8)));
    assert!(flight.shared.lost);
}
