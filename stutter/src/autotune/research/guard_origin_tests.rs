use super::*;
use crate::{
    autotune::research::resident_observer::guard_events::GuardEvent, recorder::FrameEvent,
};

fn origin() -> SourceOrigin {
    SourceOrigin {
        anchor_key: None,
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
    // Events name their descriptor by its index among the table's stable ids in sorted order.
    let at = sources
        .as_object()
        .unwrap()
        .keys()
        .position(|key| *key == id)
        .unwrap();
    assert_eq!(encoded[0]["src"], at);
    assert_eq!(encoded[1]["src"], at, "the same source keeps its reference");
    assert!(
        encoded[0]["src"].is_u64(),
        "a compact index, not the id repeated per event"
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
    // A reference that is not an index into the table.
    let mut named = encoded.clone();
    named[0]["src"] = id.clone().into();
    assert!(decode(&doc(named, sources.clone())).is_none());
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
        per_event <= 10,
        "{per_event} bytes per event over the legacy encoding"
    );
    assert!(
        compact * 3 < inline * 2,
        "compact {compact} against inline {inline}"
    );
}

fn gpu(at: u64, origin: Option<SourceOrigin>) -> GuardEvent {
    GuardEvent::Gpu {
        at,
        origin,
        sample: crate::recorder::GpuSample {
            elapsed_ms: at * 1000,
            ..Default::default()
        },
    }
}

/// A GPU sample's bracket need not meet the 2 ms direct-frame rule, only the phase-boundary allowance; frames keep the 2 ms rule.
#[test]
fn a_gpu_origin_is_held_to_the_phase_allowance_and_a_frame_origin_to_the_direct_frame_rule() {
    let wide = SourceOrigin {
        uncertainty_ns: 8_000_000,
        ..origin()
    };
    assert!(origins_sound(&[
        gpu(1, Some(wide.clone())),
        gpu(2, Some(wide.clone()))
    ]));
    assert!(!origins_sound(&[
        frame(1, Some(wide.clone())),
        frame(2, Some(wide))
    ]));
    let beyond = SourceOrigin {
        uncertainty_ns: MAX_GPU_UNCERTAINTY_NS + 1,
        ..origin()
    };
    assert!(!origins_sound(&[gpu(1, Some(beyond))]));
    // A source that states an origin for some samples and not others is not one steady source.
    assert!(!origins_sound(&[gpu(1, Some(origin())), gpu(2, None)]));
}

/// A measured bound is stated by its class, never below the measurement, so a steady source is a handful of descriptors.
#[test]
fn a_measured_bound_is_stated_by_its_class_and_never_below_the_measurement() {
    assert_eq!(stated_bound(1_400_000, true), 1_500_000);
    assert_eq!(stated_bound(1_500_000, true), 1_500_000);
    assert_eq!(stated_bound(3_000_001, false), 4_194_304);
    assert_eq!(stated_bound(0, false), 1);
    let classes: std::collections::BTreeSet<u64> = (0..2_000_000_u64)
        .step_by(997)
        .map(|ns| stated_bound(ns, true))
        .collect();
    assert!(classes.len() <= 9);
    for measured in [1, 999_999, 1_000_001, 999_999_999] {
        assert!(stated_bound(measured, false) >= measured);
        assert!(stated_bound(measured, true) >= measured);
    }
}

/// Audit 34 section 4: a descriptor is placed only against the exact monitor anchor it names: the same boot and origin bracket.
/// An unbound descriptor, another boot's, or a restarted monitor's on the same boot is not.
#[test]
fn an_origin_is_placed_only_against_the_exact_anchor_it_names() {
    use crate::metrics::source_clock::{ClockBracket, MonitorClockAnchor};
    let anchor = MonitorClockAnchor {
        boot_id: "00000000-0000-0000-0000-000000000001".into(),
        origin: ClockBracket {
            monotonic_before_ns: 100,
            boottime_ns: 122,
            realtime_ns: 1_000_000_102,
            monotonic_after_ns: 104,
        },
    };
    let bound = fixture_origin_on(&anchor);
    assert!(origins_bound(
        &[frame(1, Some(bound.clone())), frame(2, None)],
        &anchor
    ));
    assert!(!origins_bound(&[frame(1, Some(fixture_origin()))], &anchor));
    let mut restarted = anchor.clone();
    restarted.origin.monotonic_before_ns = 101;
    assert!(!origins_bound(&[gpu(1, Some(bound.clone()))], &restarted));
    let mut other_boot = anchor.clone();
    other_boot.boot_id = "00000000-0000-0000-0000-000000000002".into();
    assert!(!origins_bound(&[gpu(1, Some(bound.clone()))], &other_boot));
    // Only a monotonic stamp is placed through the monotonic anchor: no other domain carries a measured conversion.
    for clock in [OriginClock::Boottime, OriginClock::Unknown] {
        let mut foreign = bound.clone();
        foreign.clock = clock;
        assert!(!origins_bound(&[frame(1, Some(foreign.clone()))], &anchor));
        assert!(!origins_bound(&[gpu(1, Some(foreign))], &anchor));
    }
    // The binding is part of the descriptor's stable id, and an unbound legacy descriptor keeps its former encoding.
    assert_ne!(
        SourceDescriptor::of(&bound).id(),
        SourceDescriptor::of(&fixture_origin()).id()
    );
    assert!(
        !serde_json::to_string(&SourceDescriptor::of(&fixture_origin()))
            .unwrap()
            .contains("anchor_key")
    );
    assert_eq!(SourceDescriptor::of(&bound).origin(0), bound);
}

#[test]
fn frames_lost_with_no_later_frame_make_the_sequence_incomplete() {
    let lost = |lost| GuardEvent::FrameLoss { at: 5, lost };
    assert!(origins_sound(&[frame(1, Some(origin())), lost(0)]));
    assert!(!origins_sound(&[frame(1, Some(origin())), lost(3)]));
    assert!(!origins_sound(&[lost(1)]));
}
