use super::*;

#[test]
fn clear_forgets_the_throttle_readings_so_one_fresh_sample_has_no_delta() {
    let mut window = RollingWindow::new(Duration::from_secs(10));
    window.push_cpu_throttle(1_000, crate::autotune::cpu_throttle::Counter::of(5));
    window.push_cpu_throttle(2_000, crate::autotune::cpu_throttle::Counter::of(9));
    assert_eq!(window.cpu_throttle_events(), Some(4));
    window.clear();
    assert_eq!(window.cpu_throttle_events(), None);
    window.push_cpu_throttle(3_000, crate::autotune::cpu_throttle::Counter::of(12));
    assert_eq!(window.cpu_throttle_events(), None);
}

#[test]
fn a_late_old_throttle_or_loss_row_does_not_survive_behind_a_newer_one() {
    let mut window = RollingWindow::new(Duration::from_secs(10));
    window.push_cpu_throttle(20_000, crate::autotune::cpu_throttle::Counter::of(50));
    window.push_cpu_throttle(1_000, crate::autotune::cpu_throttle::Counter::of(1));
    window.push_interval_loss(20_000, 3);
    window.push_interval_loss(1_000, 7);
    assert_eq!(window.cpu_throttle.len(), 1);
    assert_eq!(window.interval_losses().len(), 1);
    assert_eq!(window.interval_losses()[0], (20_000, 3));
}

#[test]
fn forward_pruning_everything_does_not_let_an_expired_row_revive_the_window() {
    let mut window = RollingWindow::new(Duration::from_secs(10));
    window.push_frame(frame(20_000, 16.0));
    window.prune_to(60_000);
    assert!(window.is_empty());
    window.push_frame(frame(21_000, 16.0));
    window.push_interval_loss(21_000, 4);
    assert!(
        window.is_empty(),
        "rows older than the high-water window must stay dropped"
    );
}

#[test]
fn a_loss_only_window_is_not_empty_and_clear_resets_the_high_water() {
    let mut window = RollingWindow::new(Duration::from_secs(10));
    window.push_interval_loss(5_000, 2);
    assert!(!window.is_empty());
    assert_eq!(window.latest_elapsed_ms(), Some(5_000));
    window.prune_to(60_000);
    window.clear();
    // A declared clock boundary: the new epoch starts again from zero.
    window.push_interval_loss(1_000, 2);
    assert_eq!(window.interval_losses().len(), 1);
}

#[test]
fn distinct_losses_at_one_millisecond_are_both_kept() {
    let mut window = RollingWindow::new(Duration::from_secs(10));
    window.push_interval_loss(5_000, 2);
    window.push_interval_loss(5_000, 3);
    assert_eq!(window.interval_losses().iter().map(|l| l.1).sum::<u64>(), 5);
}
