use super::*;
use crate::{
    autotune::research::resident_observer::guard_events::GuardEvent, recorder::FrameEvent,
};

fn origin() -> SourceOrigin {
    SourceOrigin {
        boot_id: "boot".into(),
        clock: OriginClock::Monotonic,
        epoch: 1,
        generation: 1,
        uncertainty_ns: 500_000,
        acquired: true,
        lost_before: 0,
    }
}

fn frame(at: u64, origin: Option<SourceOrigin>) -> GuardEvent {
    GuardEvent::Frame {
        at,
        origin,
        event: FrameEvent {
            elapsed_ms: at * 1000,
            frametime_ms: 8.0,
        },
    }
}

#[test]
fn events_with_no_origin_are_legacy_and_unchanged_and_a_steady_sound_origin_is_accepted() {
    assert!(origins_sound(&[frame(1, None), frame(2, None)]));
    assert!(origins_sound(&[
        frame(1, Some(origin())),
        frame(2, Some(origin()))
    ]));
    assert!(origins_sound(&[]));
}

#[test]
fn every_unknown_delayed_lossy_uncertain_or_changing_origin_voids_the_placement() {
    let with = |edit: fn(&mut SourceOrigin)| {
        let mut changed = origin();
        edit(&mut changed);
        origins_sound(&[frame(1, Some(origin())), frame(2, Some(changed))])
    };
    assert!(!with(|o| o.clock = OriginClock::Unknown));
    assert!(!with(|o| o.acquired = false));
    assert!(!with(|o| o.lost_before = 1));
    assert!(!with(|o| o.uncertainty_ns = MAX_UNCERTAINTY_NS + 1));
    assert!(!with(|o| o.epoch = 2), "an epoch change");
    assert!(!with(|o| o.generation = 2), "a reset or restart");
    assert!(!with(|o| o.boot_id = "other".into()), "another boot");
    assert!(!with(|o| o.clock = OriginClock::Boottime), "another clock");
    // Half the events with an origin and half without is not one steady source.
    assert!(!origins_sound(&[frame(1, Some(origin())), frame(2, None)]));
    assert!(!origins_sound(&[frame(1, None), frame(2, Some(origin()))]));
}

#[test]
fn the_guard_facts_refuse_an_attempt_whose_frame_origin_changed_midway() {
    use crate::autotune::research::resident_observer::guard_events::guards_over;
    let mut moved = origin();
    moved.epoch = 2;
    let events: Vec<GuardEvent> = (100..110)
        .map(|at| frame(at, Some(if at < 105 { origin() } else { moved.clone() })))
        .collect();
    assert!(guards_over(&events, 1, 100, 110).is_none());
}
