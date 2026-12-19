use super::*;
use crate::ebpf_loader::DropCountersSnapshot;

fn lost(events: u64) -> DropCountersSnapshot {
    DropCountersSnapshot {
        ringbuf_reserve_failed: events,
        ..Default::default()
    }
}

fn lossy(elapsed_ms: u64, task: u32, events: u64) -> IntervalRecord {
    IntervalRecord {
        task,
        drop_counters: lost(events),
        ..interval(elapsed_ms, 3)
    }
}

#[test]
fn a_cumulative_counter_that_stops_moving_loses_nothing_after_the_first_interval() {
    let mut previous = DropCountersSnapshot::default();
    let mut losses = Vec::new();
    for cumulative in [0, 1, 1, 1] {
        let now = lost(cumulative);
        losses.push(now.delta_since(&previous).total());
        previous = now;
    }
    assert_eq!(losses, vec![0, 1, 0, 0]);
}

#[test]
fn a_counter_that_restarts_after_a_reload_counts_from_zero() {
    assert_eq!(lost(2).delta_since(&lost(9)).total(), 2);
    assert_eq!(lost(11).delta_since(&lost(9)).total(), 2);
}

#[test]
fn a_reload_that_passes_the_old_reading_is_all_new_loss_and_the_same_load_is_a_plain_difference() {
    // E-06: 5, reload, 8 is 8 lost (the kernel counter restarted at zero), not 3.
    let at = |events: u64, generation: u64| DropCountersSnapshot {
        load_generation: generation,
        ..lost(events)
    };
    assert_eq!(at(8, 2).delta_since(&at(5, 1)).total(), 8);
    assert_eq!(at(8, 1).delta_since(&at(5, 1)).total(), 3);
    assert_eq!(at(2, 2).delta_since(&at(5, 1)).total(), 2);
}

#[test]
fn the_window_counts_each_interval_once_however_many_tasks_it_scored() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_intervals((1..=40).map(|task| lossy(1000, task, 1)));
    window.push_intervals((1..=40).map(|task| lossy(2000, task, 0)));
    assert_eq!(window.drop_total(), 1);
}

#[test]
fn an_old_loss_does_not_poison_a_window_that_no_longer_holds_it() {
    let mut window = RollingWindow::new(Duration::from_secs(5));
    window.push_intervals([lossy(1000, 1, 4)]);
    for second in 2..=12 {
        window.push_intervals([lossy(second * 1000, 1, 0)]);
    }
    assert_eq!(window.drop_total(), 0);
}

#[test]
fn a_new_loss_inside_the_window_is_counted_and_fails_the_zero_loss_policy() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_intervals([lossy(1000, 1, 0), lossy(2000, 1, 2)]);
    assert_eq!(window.drop_total(), 2);
}

#[test]
fn loss_in_an_interval_without_any_task_record_still_counts_and_ages_out() {
    let mut window = RollingWindow::new(std::time::Duration::from_secs(10));
    window.push_intervals([lossy(1000, 1, 0)]);
    window.push_interval_loss(2000, 3);
    assert_eq!(window.drop_total(), 3);
    // The same interval's records and loss entry describe one loss, not two.
    window.push_intervals([lossy(3000, 1, 2)]);
    window.push_interval_loss(3000, 2);
    assert_eq!(window.drop_total(), 5);
    window.push_interval_loss(30_000, 0);
    assert_eq!(window.drop_total(), 0);
}

#[test]
fn a_counter_that_restarts_and_passes_its_old_reading_is_still_all_new() {
    let generation = |events: u64, load_generation: u64| DropCountersSnapshot {
        load_generation,
        ..lost(events)
    };
    // 5 lost, the programs were reloaded, now 8: all 8 happened after the reload.
    assert_eq!(generation(8, 2).delta_since(&generation(5, 1)).total(), 8);
    // The same load: 8 after 5 is 3.
    assert_eq!(generation(8, 1).delta_since(&generation(5, 1)).total(), 3);
    // The result carries the newer generation, so the next interval compares with it.
    assert_eq!(
        generation(8, 2)
            .delta_since(&generation(5, 1))
            .load_generation,
        2
    );
}

/// A counter that could not be read is unknown loss, so the window that saw it is not clean.
#[test]
fn an_unreadable_counter_counts_as_loss() {
    let unreadable = DropCountersSnapshot {
        unreadable_counters: 1,
        ..Default::default()
    };
    assert_eq!(unreadable.total(), 1);
    assert_eq!(unreadable.total_excluding_block_io(), 1);
    assert_eq!(unreadable.delta_since(&unreadable).total(), 1);
}

/// What the bus lost for a consumer is loss like any kernel drop: it is differenced per
/// interval and fails the window's zero-loss policy.
#[test]
fn consumer_side_loss_reaches_the_window_once() {
    let bus = |frames: u64, intervals: u64| DropCountersSnapshot {
        consumer_lost_frames: frames,
        consumer_lost_intervals: intervals,
        ..Default::default()
    };
    let first = bus(2, 1).delta_since(&DropCountersSnapshot::default());
    assert_eq!(first.total(), 3);
    let unchanged = bus(2, 1).delta_since(&bus(2, 1));
    assert_eq!(unchanged.total(), 0);
    // A restarted monitor has a new bus counting from zero: its readings are all new.
    assert_eq!(bus(1, 0).delta_since(&bus(2, 1)).total(), 1);

    let mut window = RollingWindow::new(std::time::Duration::from_secs(30));
    window.push_intervals([lossy(1000, 1, 0)]);
    window.push_interval_loss(1000, first.total());
    window.push_interval_loss(2000, unchanged.total());
    assert_eq!(window.drop_total(), 3);
}
