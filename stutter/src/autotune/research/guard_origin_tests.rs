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

type Encode = fn(&[GuardEvent]) -> (serde_json::Value, serde_json::Value);
type Decode = fn(&serde_json::Value) -> Option<Vec<GuardEvent>>;

fn codec() -> (Encode, Decode) {
    use crate::autotune::research::resident_observer::guard_events::{
        decode_events, encode_events,
    };
    (encode_events, decode_events)
}

fn doc(events: serde_json::Value, sources: serde_json::Value) -> serde_json::Value {
    serde_json::json!({ "events": events, "sources": sources })
}

#[test]
fn origins_are_encoded_once_per_descriptor_with_stable_ids_and_decode_exactly() {
    let (encode, decode) = codec();
    let mut lossy = origin();
    lossy.lost_before = 3;
    let mut next = origin();
    next.generation = 2;
    let events = vec![
        frame(1, Some(origin())),
        frame(2, Some(lossy)),
        frame(3, Some(next)),
        frame(4, None),
    ];
    let (encoded, sources) = encode(&events);
    assert_eq!(
        sources.as_object().unwrap().len(),
        2,
        "one descriptor per generation"
    );
    let id = SourceDescriptor::of(&origin()).id();
    assert_eq!(encoded[0]["src"], id.as_str());
    assert_eq!(
        encoded[1]["src"],
        id.as_str(),
        "the same source keeps its id"
    );
    assert_eq!(encoded[1]["src_lost"], 3);
    assert!(encoded[0].get("origin").is_none() && encoded[3].get("src").is_none());
    let decoded = decode(&doc(encoded.clone(), sources.clone())).unwrap();
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::to_value(&events).unwrap()
    );
    // A separately encoded batch of the same source names it by the same id.
    let (_, again) = encode(&events[..1]);
    assert_eq!(again.as_object().unwrap().keys().next().unwrap(), &id);
}

#[test]
fn a_dangling_forged_or_unused_descriptor_and_a_stray_loss_count_are_not_the_encoding() {
    let (encode, decode) = codec();
    let (encoded, sources) = encode(&[frame(1, Some(origin()))]);
    let id = SourceDescriptor::of(&origin()).id();
    // A reference with no descriptor.
    assert!(decode(&doc(encoded.clone(), serde_json::json!({}))).is_none());
    // A descriptor edited under its old id.
    let mut forged = sources.clone();
    forged[&id]["uncertainty_ns"] = 1.into();
    assert!(decode(&doc(encoded.clone(), forged)).is_none());
    // A descriptor nothing uses.
    let mut extra = sources.clone();
    let mut other = origin();
    other.epoch = 9;
    let unused = SourceDescriptor::of(&other);
    extra[unused.id()] = serde_json::to_value(&unused).unwrap();
    assert!(decode(&doc(encoded.clone(), extra)).is_none());
    // A loss count on an event that names no source.
    let (plain, _) = encode(&[frame(1, None)]);
    let mut lossy = plain.clone();
    lossy[0]["src_lost"] = 2.into();
    assert!(decode(&serde_json::json!({ "events": lossy })).is_none());
    // The earlier format (no table, no references) still decodes, unchanged.
    let legacy = serde_json::json!({ "events": serde_json::to_value([frame(1, None)]).unwrap() });
    assert_eq!(decode(&legacy).unwrap().len(), 1);
}

#[test]
fn a_twenty_minute_rate_of_sourced_events_costs_a_reference_per_event_not_a_whole_origin() {
    let (encode, _) = codec();
    // 20 minutes at 144 frames per second.
    let events: Vec<GuardEvent> = (0..20 * 60 * 144)
        .map(|at| frame(at, Some(origin())))
        .collect();
    let bare: Vec<GuardEvent> = (0..20 * 60 * 144).map(|at| frame(at, None)).collect();
    let (encoded, sources) = encode(&events);
    let compact = serde_json::to_vec(&doc(encoded, sources)).unwrap().len();
    let inline = serde_json::to_vec(&events).unwrap().len();
    let legacy = serde_json::to_vec(&bare).unwrap().len();
    let per_event = (compact - legacy) / events.len();
    assert!(
        per_event <= 30,
        "{per_event} bytes per event over the legacy encoding"
    );
    assert!(
        compact * 3 < inline * 2,
        "compact {compact} against inline {inline}"
    );
}
