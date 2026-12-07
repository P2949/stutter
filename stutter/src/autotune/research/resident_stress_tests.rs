//! A realistic 20-minute window at a high event rate, through the observer and the archive: what is kept stays within the
//! envelope the evidence cap admits, the cap's loss is recorded rather than silent, and the window still archives.

use super::*;
use crate::{
    autotune::research::resident_observer::{
        archive::{MAX_CHUNK_BYTES, encode},
        guard_events::{GuardEvent, MAX_EVENTS},
    },
    recorder::FrameEvent,
};

#[test]
fn a_twenty_minute_high_rate_window_is_bounded_recorded_as_lossy_and_still_archives() {
    let target = ChildTarget {
        pid: stutter_core::ids::Pid::new(4242),
        start_ticks: 99,
        uid: 1000,
    };
    let mut observer = ResidentObserver::default();
    observer.arm(target, Some(0), 1_000);
    // Twenty minutes of 240 fps frames, with the sources' own loss reported on the way: more events than the guard bound.
    let (seconds, fps) = (1_200u64, 240u64);
    for second in 0..seconds {
        for frame in 0..fps {
            observer.observe_frame_at(
                &FrameEvent {
                    elapsed_ms: second * 1_000 + frame * 1_000 / fps,
                    frametime_ms: 1_000.0 / fps as f64,
                },
                1_000 + second,
                Some(crate::autotune::research::resident_observer::guard_events::origin::fixture_origin()),
            );
        }
        if second % 60 == 0 {
            observer.observe_intervals(&[], 3);
        }
    }
    let window = observer.freeze(1_000 + seconds).remove(0);
    // The bound was passed and the window says so: a capture that did not fit is never presented as whole.
    assert!(seconds * fps > MAX_EVENTS as u64);
    assert!(window.guard_events_truncated);
    assert_eq!(window.lost_events, 3 * (seconds / 60));
    // The memory the kept events can occupy at their bound, and the bytes the window archives as.
    let held = MAX_EVENTS * std::mem::size_of::<GuardEvent>();
    assert!(held < 64 * 1024 * 1024, "{held} bytes held at the bound");
    let row = window_record(&window);
    let archived = serde_json::to_vec(&row).unwrap().len() as u64;
    assert!(archived < MAX_CHUNK_BYTES, "{archived} bytes");
    assert_eq!(encode("resident-windows.json", &[row]).unwrap().len(), 2);
}
