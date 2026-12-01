//! The monitoring treatment's per-attempt record.

use super::*;

fn state(off: bool, restarts: u64, intervals: u64) -> Observed {
    Observed {
        off,
        restarts,
        intervals,
        cpu_ticks: intervals * 2,
    }
}

#[test]
fn an_attempt_is_steady_only_in_its_sides_state_with_no_restart_between() {
    use Treatment::{Off, On};
    let off = attempt(0, Off, state(true, 1, 40), state(true, 1, 40));
    assert!(off.steady && off.intervals == 0);
    let on = attempt(1, On, state(false, 1, 40), state(false, 1, 90));
    assert!(on.steady && on.intervals == 50 && on.controller_cpu_ticks == 100);
    // Still running at launch, restarted between, or in the other side's state.
    assert!(!attempt(0, Off, state(false, 1, 40), state(true, 1, 41)).steady);
    assert!(!attempt(0, Off, state(true, 1, 40), state(true, 2, 40)).steady);
    assert!(!attempt(1, On, state(false, 1, 40), state(true, 1, 41)).steady);
}

#[test]
fn the_switch_reports_what_the_session_did_not_what_was_asked() {
    let mut switch = MonitorSwitch::default();
    switch.want_off(true);
    assert!(switch.wanted_off() && !switch.observed().off);
    switch.stopped();
    switch.restarted();
    switch.interval();
    assert_eq!(
        switch.observed(),
        Observed {
            cpu_ticks: 0,
            ..state(false, 1, 1)
        }
    );
}
