//! Pressure-read and correlation-window report tests.

use super::*;

#[test]
fn a_measured_zero_pressure_is_told_from_a_channel_never_read() {
    let measured_zero = pressure_interval(100, 0.0, 0.0, 0.0, 0.0, 0.0);
    let mut unread = pressure_interval(200, 0.0, 0.0, 0.0, 0.0, 0.0);
    unread.psi_read = false;
    unread.cpu_psi_read = false;
    unread.io_psi_read = false;

    let read = build_pressure_timeline(&[measured_zero], &[], 50);
    assert!(read.coverage.has_mem_psi && read.coverage.has_io_psi && read.coverage.has_cpu_psi);
    assert_eq!(read.max_mem_some, Some(0.0));
    assert_eq!(read.windows[0].mem_some, Some(0.0));

    let none = build_pressure_timeline(&[unread], &[], 50);
    assert!(!none.coverage.has_mem_psi && !none.coverage.has_io_psi && !none.coverage.has_cpu_psi);
    assert_eq!(none.max_mem_some, None);
    assert_eq!(none.windows[0].mem_some, None);
}

#[test]
fn a_correlation_window_reaches_back_to_elapsed_zero() {
    let session = minimal_session_for_report_test();
    let frame = FrameEvent {
        elapsed_ms: 0,
        frametime_ms: 40.0,
    };
    let windows = analysis::compute_correlation_windows(&session, &[], &[frame], 5_000_000);
    assert_eq!(windows.windows_ms, vec![(0, 2_000)]);
}
