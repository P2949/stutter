use std::time::Duration;

use super::*;

fn target(pid: u32) -> ChildTarget {
    ChildTarget {
        pid: stutter_core::ids::Pid::new(pid),
        start_ticks: 99,
        uid: 1000,
    }
}

fn source(pid: u32) -> SourceSnapshot {
    SourceSnapshot {
        producer_pid: Some(pid),
        producer_start_ticks: Some(99),
        generation: None,
        dropped_frames: 0,
        unexplained_gaps: 0,
        healthy: true,
        competing_targets: 0,
        alignment_uncertainty_ms: 0.5,
        frame_age: Some(Duration::from_millis(10)),
    }
}

fn observe(frames: u64, snapshot: Option<SourceSnapshot>) -> AttemptTelemetry {
    let mut observer = TelemetryObserver::default();
    observer.arm(target(4242), Some(0));
    for _ in 0..frames {
        observer.count_frame();
    }
    if let Some(snapshot) = snapshot {
        observer.observe_source(snapshot);
    }
    observer.take_receipts().remove(0)
}

#[test]
fn a_bound_healthy_lossless_source_with_enough_frames_is_eligible() {
    let receipt = observe(2_400, Some(source(4242)));
    assert!(receipt.source_bound_to_game && receipt.source_healthy);
    assert_eq!(receipt.frames, 2_400);
    assert_eq!(receipt.frame_verdict, "Eligible");
    assert_eq!(receipt.clock_alignment_ns, Some(500_000));
}

#[test]
fn each_defect_names_itself_and_an_unknown_is_never_zero() {
    // No source at all: unavailable, whatever frames were counted.
    assert_eq!(observe(5_000, None).frame_verdict, "Unavailable");
    // A source bound to another process is the wrong renderer.
    assert_eq!(
        observe(5_000, Some(source(777))).frame_verdict,
        "WrongRenderer"
    );
    // Too few frames.
    assert_eq!(
        observe(100, Some(source(4242))).frame_verdict,
        "TooFewFrames"
    );
    // Loss and gaps.
    let mut lossy = source(4242);
    lossy.dropped_frames = 3;
    assert_eq!(observe(5_000, Some(lossy)).frame_verdict, "Lossy");
    let mut gapped = source(4242);
    gapped.unexplained_gaps = 1;
    assert_eq!(observe(5_000, Some(gapped)).frame_verdict, "Lossy");
    // An unhealthy or silent source is stale; competing games make the swapchain ambiguous.
    let mut sick = source(4242);
    sick.healthy = false;
    assert_eq!(observe(5_000, Some(sick)).frame_verdict, "Stale");
    let mut silent = source(4242);
    silent.frame_age = None;
    assert_eq!(observe(5_000, Some(silent)).frame_verdict, "Stale");
    let mut old = source(4242);
    old.frame_age = Some(Duration::from_secs(30));
    assert_eq!(observe(5_000, Some(old)).frame_verdict, "Stale");
    let mut shared = source(4242);
    shared.competing_targets = 1;
    assert_eq!(
        observe(5_000, Some(shared)).frame_verdict,
        "DuplicateSwapchain"
    );
    // A clock we cannot align to within the bound.
    let mut loose = source(4242);
    loose.alignment_uncertainty_ms = 10.0;
    assert_eq!(observe(5_000, Some(loose)).frame_verdict, "ClockUncertain");
    let mut unknown = source(4242);
    unknown.alignment_uncertainty_ms = f64::NAN;
    assert_eq!(
        observe(5_000, Some(unknown)).frame_verdict,
        "ClockUncertain"
    );
}

#[test]
fn a_new_process_ends_the_previous_attempt_and_frames_count_only_while_observing() {
    let mut observer = TelemetryObserver::default();
    observer.count_frame(); // nothing attested yet: not counted
    observer.arm(target(1), Some(0));
    observer.count_frame();
    observer.count_frame();
    observer.arm(target(1), Some(0)); // the same process continues
    observer.count_frame();
    observer.arm(target(2), Some(1)); // a new attempt
    observer.count_frame();
    assert!(observer.is_observing());
    let receipts = observer.take_receipts();
    assert_eq!(
        receipts
            .iter()
            .map(|r| (u32::from(r.pid), r.frames))
            .collect::<Vec<_>>(),
        [(1, 3), (2, 1)]
    );
    assert!(!observer.is_observing());
    assert!(observer.take_receipts().is_empty());
}

fn over_time(snapshots: Vec<SourceSnapshot>) -> AttemptTelemetry {
    let mut observer = TelemetryObserver::default();
    observer.arm(target(4242), Some(0));
    for snapshot in snapshots {
        for _ in 0..1_000 {
            observer.count_frame();
        }
        observer.observe_source(snapshot);
    }
    observer.take_receipts().remove(0)
}

#[test]
fn a_source_must_be_bound_and_healthy_across_the_whole_attempt_not_just_at_its_end() {
    // Healthy throughout, from one producer: eligible, and the receipt says how much was seen.
    let steady = over_time(vec![source(4242), source(4242), source(4242)]);
    assert_eq!(steady.frame_verdict, "Eligible");
    assert_eq!((steady.snapshots, steady.source_epochs), (3, 1));

    // Unhealthy part-way, healthy again at the end: the last snapshot does not undo the fault.
    let mut sick = source(4242);
    sick.healthy = false;
    let recovered = over_time(vec![source(4242), sick, source(4242)]);
    assert!(!recovered.source_healthy);
    assert_ne!(recovered.frame_verdict, "Eligible");

    // Bound to another process part-way, then to the game: not one continuous window.
    let switched = over_time(vec![source(777), source(4242), source(4242)]);
    assert!(!switched.source_bound_to_game);
    assert_eq!(switched.source_epochs, 2);
    assert_ne!(switched.frame_verdict, "Eligible");

    // The same process reappearing under a new start time is a different producer.
    let mut restarted = source(4242);
    restarted.producer_start_ticks = Some(100);
    let reborn = over_time(vec![source(4242), restarted, source(4242)]);
    assert!(!reborn.source_bound_to_game);
    assert_ne!(reborn.frame_verdict, "Eligible");

    // A new instance numbered by its owner is a source change though every counter still reads the same. A number first
    // appearing is not: the source had not opened yet.
    let numbered = |generation: Option<u64>| {
        let mut snapshot = source(4242);
        snapshot.generation = generation;
        snapshot
    };
    let opened = over_time(vec![numbered(None), numbered(Some(0)), numbered(Some(0))]);
    assert_eq!(
        (opened.source_epochs, opened.source_generation),
        (1, Some(0))
    );
    let replaced = over_time(vec![
        numbered(Some(0)),
        numbered(Some(1)),
        numbered(Some(1)),
    ]);
    assert!(!replaced.source_bound_to_game);
    assert_eq!(
        (replaced.source_epochs, replaced.source_generation),
        (2, Some(1))
    );
}

#[test]
fn frames_are_bucketed_by_second_and_a_flood_of_distinct_seconds_is_flagged_not_dropped_silently() {
    let mut observer = TelemetryObserver::default();
    observer.arm(target(4242), Some(0));
    for second in [100, 100, 100, 101, 105] {
        observer.count_frame_at(second);
    }
    let receipt = observer.take_receipts().remove(0);
    assert_eq!(receipt.frames, 5);
    assert_eq!(receipt.frame_seconds, vec![(100, 3), (101, 1), (105, 1)]);
    assert!(!receipt.frame_seconds_truncated);
    // More distinct seconds than are kept: the total is still counted, and the buckets say they are
    // incomplete.
    let mut flood = TelemetryObserver::default();
    flood.arm(target(4242), Some(0));
    for second in 0..(MAX_FRAME_SECONDS as u64 + 5) {
        flood.count_frame_at(second);
    }
    let receipt = flood.take_receipts().remove(0);
    assert_eq!(receipt.frames, MAX_FRAME_SECONDS as u64 + 5);
    assert_eq!(receipt.frame_seconds.len(), MAX_FRAME_SECONDS);
    assert!(receipt.frame_seconds_truncated);
}

#[test]
fn a_delivery_is_counted_only_for_the_attempts_own_process() {
    let mut observer = TelemetryObserver::default();
    observer.arm(target(4242), Some(0));
    let poll = Delivery {
        delivered: 7,
        old_epoch: 2,
        unplaced: 1,
        replayed: 3,
    };
    observer.count_delivery(&source(4242), poll);
    observer.count_delivery(&source(4242), poll);
    observer.count_delivery(&source(7), poll);
    let receipt = observer.take_receipts().remove(0);
    assert_eq!(
        (
            receipt.delivered_frames,
            receipt.old_epoch_frames,
            receipt.unplaced_rows,
            receipt.replayed_rows
        ),
        (14, 4, 2, 6)
    );
}

/// A source that was replaced restarts its loss counters, and one that went away left a hole: neither is one
/// measurement window, whatever its last snapshot says.
#[test]
fn a_cut_source_is_not_continuous_and_keeps_the_losses_the_earlier_instance_showed() {
    let run = |between: &dyn Fn(&mut TelemetryObserver)| {
        let mut observer = TelemetryObserver::default();
        observer.arm(target(4242), Some(0));
        // Before any source exists, its absence says nothing.
        observer.observe_source_absent();
        let mut lossy = source(4242);
        lossy.dropped_frames = 7;
        observer.observe_source(lossy);
        between(&mut observer);
        for _ in 0..2_400 {
            observer.count_frame();
        }
        observer.observe_source(source(4242));
        observer.take_receipts().remove(0)
    };
    let replaced = run(&|_| {});
    assert_eq!(replaced.dropped_frames, 7);
    assert_eq!(replaced.source_epochs, 2);
    assert!(!replaced.source_bound_to_game);
    assert_ne!(replaced.frame_verdict, "Eligible");

    let mut observer = TelemetryObserver::default();
    observer.arm(target(4242), Some(0));
    observer.observe_source(source(4242));
    observer.observe_source_absent();
    for _ in 0..2_400 {
        observer.count_frame();
    }
    observer.observe_source(source(4242));
    let gone = observer.take_receipts().remove(0);
    assert!(!gone.source_bound_to_game);
    assert_ne!(gone.frame_verdict, "Eligible");
}
