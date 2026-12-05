use super::*;

fn epoch(unix: u64, events: u64, max_ns: u64, bucket: usize) -> Epoch {
    let mut counts = vec![0; LatencyHistogram::new().snapshot().len()];
    counts[bucket] = events;
    Epoch {
        unix,
        source_ms: unix.saturating_sub(1) * 1_000,
        scheduler_timing: Some(super::fixture_timing(unix.saturating_sub(1) * 1_000)),
        events,
        max_ns,
        counts,
    }
}

#[test]
fn a_population_is_only_the_epochs_wholly_inside_the_stretch_in_the_canonical_layout() {
    let epochs = [
        epoch(98, 10, 500, 0),
        epoch(99, 20, 900, 0),
        epoch(100, 30, 900, 0),
        epoch(101, 40, 900, 0),
        epoch(102, 50, 300, 1),
        epoch(103, 60, 200, 1),
        epoch(109, 70, 700, 2),
        epoch(110, 80, 100, 2),
        epoch(111, 90, 100, 2),
    ];
    let (buckets, max_ns, events) = population(&epochs, 100, 110).unwrap();
    // Each edge is known to a second: the epochs holding the second before the stretch (stamped 100 and 101, whose spans
    // reach within a second of its start) and those within a second of its end (110, 111) are boundary intervals.
    assert_eq!((events, max_ns), (180, 700));
    assert_eq!((buckets[1].count, buckets[2].count), (110, 70));
    assert_eq!(buckets.iter().map(|b| b.count).sum::<u64>(), 180);
    // The first epoch's start is unknown, so it never counts.
    assert_eq!(population(&epochs[..1], 0, 1_000).unwrap().2, 0);
    // An epoch in another layout is refused, not reinterpreted.
    let mut odd = epoch(101, 1, 1, 0);
    odd.counts.pop();
    assert_eq!(population(&[epoch(100, 1, 1, 0), odd], 0, 1_000), None);
}

#[test]
fn a_treated_population_must_share_the_gate_boundary_clock_mapping() {
    let epochs = [
        epoch(98, 10, 500, 0),
        epoch(99, 20, 900, 0),
        epoch(100, 30, 900, 0),
        epoch(101, 40, 900, 0),
        epoch(102, 50, 300, 1),
        epoch(103, 60, 200, 1),
        epoch(109, 70, 700, 2),
        epoch(110, 80, 100, 2),
        epoch(111, 90, 100, 2),
    ];
    let bracket = epochs[5].scheduler_timing.as_ref().unwrap().capture;
    assert!(population_with_gate_boundaries(&epochs, 100, 110, &[bracket, bracket]).is_some());

    let mut shifted = bracket;
    shifted.realtime_ns += 1_000_000;
    assert_eq!(
        population_with_gate_boundaries(&epochs, 100, 110, &[bracket, shifted]),
        None,
        "a gate bracket outside the scheduler source's common offset cannot qualify the action population"
    );
    assert_eq!(
        gate_clock_boundaries(&serde_json::json!({"applied_unix": 1_000})),
        None,
        "missing apply and restore clocks leave no action boundary proof"
    );
    let unix = bracket.realtime_ns / 1_000_000_000;
    let boundary_receipt = serde_json::json!({
        "applied_unix": unix,
        "settled_unix": unix,
        "applied_clock": bracket,
        "settled_clock": bracket,
    });
    assert!(gate_clock_boundaries(&boundary_receipt).is_some());
    let mut shifted_unix = boundary_receipt.clone();
    shifted_unix["applied_unix"] = unix.saturating_add(1).into();
    assert_eq!(
        gate_clock_boundaries(&shifted_unix),
        None,
        "the whole-second action boundary must come from its bracketed realtime sample"
    );
    let reversed = serde_json::json!({
        "applied_clock": bracket,
        "settled_clock": epochs[4].scheduler_timing.as_ref().unwrap().capture,
    });
    assert_eq!(
        gate_clock_boundaries(&reversed),
        None,
        "a restoration bracket preceding apply cannot establish an exposure"
    );

    let clock = |before: u64, realtime: u64| crate::metrics::source_clock::ClockBracket {
        monotonic_before_ns: before,
        boottime_ns: before,
        realtime_ns: realtime,
        monotonic_after_ns: before + 10,
    };
    let measurement = serde_json::json!({
        "applied_unix": 101,
        "settled_unix": 104,
        "measure_from_unix": 102,
        "measure_until_unix": 103,
        "applied_clock": clock(900_000_000, 101_000_000_000),
        "measure_from_clock": [
            clock(1_900_000_000, 101_900_000_000),
            clock(2_100_000_000, 102_100_000_000),
        ],
        "measure_until_clock": [
            clock(2_900_000_000, 102_900_000_000),
            clock(3_100_000_000, 103_100_000_000),
        ],
        "settled_clock": clock(4_000_000_000, 104_000_000_000),
    });
    assert_eq!(gate_clock_boundaries(&measurement).unwrap().len(), 6);
    let mut missing = measurement.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("measure_until_clock");
    assert_eq!(gate_clock_boundaries(&missing), None);
    let mut reversed_boundary = measurement;
    reversed_boundary["measure_from_clock"] = serde_json::json!([
        clock(2_100_000_000, 102_100_000_000),
        clock(1_900_000_000, 101_900_000_000),
    ]);
    assert_eq!(gate_clock_boundaries(&reversed_boundary), None);
}

#[test]
fn the_off_attempt_is_read_over_the_same_offsets_from_its_own_start() {
    let receipt = serde_json::json!({ "applied_unix": 1_300, "measure_from_unix": 0, "measure_until_unix": u64::MAX, "settled_unix": 1_900 });
    let treated = treated_interval(&receipt).unwrap();
    assert_eq!(treated, (1_300, 1_900));
    // The On attempt started at 1_000 (the action 300 s in); the Off attempt started at 5_000.
    assert_eq!(
        pair_ranges(treated, 1_000, 5_000),
        ((1_300, 1_900), (5_300, 5_900))
    );
    // A receipt that never shows a held interval has none.
    assert_eq!(
        treated_interval(
            &serde_json::json!({ "applied_unix": 5, "measure_from_unix": 0, "measure_until_unix": u64::MAX, "settled_unix": 5 })
        ),
        None
    );
    assert_eq!(treated_interval(&serde_json::json!({})), None);
}

/// Only the controller's own scored window is measured, within the time the action was held; a receipt without one
/// gives no stretch at all.
#[test]
fn the_measured_stretch_is_the_controllers_window_within_the_held_time() {
    let receipt = serde_json::json!({
        "applied_unix": 1_000, "settled_unix": 1_400,
        "measure_from_unix": 1_030, "measure_until_unix": 1_330,
    });
    assert_eq!(treated_interval(&receipt), Some((1_030, 1_330)));
    let wider = serde_json::json!({
        "applied_unix": 1_000, "settled_unix": 1_200,
        "measure_from_unix": 900, "measure_until_unix": 1_330,
    });
    assert_eq!(treated_interval(&wider), Some((1_000, 1_200)));
    for receipt in [
        serde_json::json!({ "applied_unix": 1_000, "settled_unix": 1_400 }),
        serde_json::json!({ "applied_unix": 1_000, "settled_unix": 1_400,
            "measure_from_unix": null, "measure_until_unix": null }),
        serde_json::json!({ "applied_unix": 1_000, "settled_unix": 1_100,
            "measure_from_unix": 1_200, "measure_until_unix": 1_300 }),
    ] {
        assert_eq!(treated_interval(&receipt), None, "{receipt}");
    }
}

#[test]
fn source_clocks_that_go_back_give_no_population() {
    let mut reversed = [
        epoch(100, 1, 1, 0),
        epoch(105, 1, 1, 0),
        epoch(104, 1, 1, 0),
    ];
    reversed[2].source_ms = reversed[1].source_ms - 1;
    assert_eq!(population(&reversed, 0, 1_000), None);
}

#[test]
fn a_source_interval_seen_twice_or_a_restarted_source_gives_no_population() {
    let at = |unix: u64, source_ms: u64| Epoch {
        source_ms,
        scheduler_timing: Some(super::fixture_timing(source_ms)),
        ..epoch(unix, 1, 1, 0)
    };
    assert!(population(&[at(100, 1_000), at(101, 2_000)], 0, 1_000).is_some());
    // The same source interval again, and a source that began anew, however the arrivals are stamped.
    assert_eq!(
        population(&[at(100, 1_000), at(101, 1_000)], 0, 1_000),
        None
    );
    assert_eq!(population(&[at(100, 5_000), at(101, 10)], 0, 1_000), None);
    // A source that states no clock gives no population: arrival order alone places nothing.
    assert_eq!(population(&[at(100, 0), at(101, 0)], 0, 1_000), None);
}

/// Epochs are placed by the source's clock: one delivered late still lands where its events happened, and one that
/// states no source time makes the record unusable.
#[test]
fn a_late_delivery_does_not_move_an_epochs_events_and_a_missing_source_time_refuses() {
    let mut epochs = [
        epoch(100, 1, 1, 0),
        epoch(101, 20, 900, 1),
        epoch(102, 30, 700, 1),
        epoch(103, 40, 700, 1),
        epoch(104, 50, 700, 1),
    ];
    // The fourth interval happened at 103 but arrived at 107.
    epochs[3].unix = 107;
    epochs[4].unix = 108;
    let late = epochs.clone();
    // Placed by the source's clock and calibrated by the three deliveries that agree: the late one still counts, and the
    // intervals within a second of either edge do not.
    assert_eq!(population(&late, 100, 104).unwrap().2, 30 + 40);
    // Even wildly delayed deliveries leave source-timed intervals in the same population.
    let mut scattered = late.clone();
    for (epoch, unix) in scattered.iter_mut().zip([100, 103, 106, 109, 112]) {
        epoch.unix = unix;
    }
    assert_eq!(population(&scattered, 100, 104).unwrap().2, 30 + 40);
    let mut wall_clock_step = late.clone();
    wall_clock_step[3]
        .scheduler_timing
        .as_mut()
        .unwrap()
        .capture
        .realtime_ns += 1_000_000_000;
    assert_eq!(population(&wall_clock_step, 100, 104), None);
    let mut unsourced = late.clone();
    unsourced[1].source_ms = 0;
    assert_eq!(population(&unsourced, 100, 104), None);
}

fn stretched(index: usize, wakeup_back_ns: u64, switch_forward_ns: u64) -> Vec<Epoch> {
    let mut epochs = vec![
        epoch(98, 10, 500, 0),
        epoch(99, 20, 900, 0),
        epoch(100, 30, 900, 0),
        epoch(101, 40, 900, 0),
        epoch(102, 50, 300, 1),
        epoch(103, 60, 200, 1),
        epoch(109, 70, 700, 2),
        epoch(110, 80, 100, 2),
        epoch(111, 90, 100, 2),
    ];
    let span = &mut epochs[index].scheduler_timing.as_mut().unwrap().span;
    span.wakeup_ns -= wakeup_back_ns;
    span.switch_ns += switch_forward_ns;
    epochs
}

#[test]
fn an_interval_whose_samples_reach_outside_the_phase_is_not_in_its_population() {
    // Epoch 102 (index 4) sits well inside [100, 110] by its source stamps.
    assert_eq!(population(&stretched(4, 0, 0), 100, 110).unwrap().2, 180);
    // A sample that woke up three seconds earlier, before the phase began, contaminates the interval.
    assert_eq!(
        population(&stretched(4, 3_000_000_000, 0), 100, 110)
            .unwrap()
            .2,
        130
    );
    // A switch-in recorded after its own capture is an invalid timing and refuses the whole population.
    assert_eq!(population(&stretched(5, 0, 9_000_000_000), 100, 110), None);
    // One switched in after the phase ended is outside it though its stamp is inside.
    let timings = stretched(5, 0, 0);
    let timings: Vec<_> = timings
        .iter()
        .map(|e| e.scheduler_timing.clone().unwrap())
        .collect();
    let map = SourceClockMap::from_timings(&timings).unwrap();
    let mut late = timings[5].span;
    assert!(map.span_inside(late, 100, 110));
    late.switch_ns += 9_000_000_000;
    assert!(!map.span_inside(late, 100, 110));
    // A span that runs backward is an invalid timing and refuses the population.
    let mut inverted = stretched(4, 0, 0);
    let span = &mut inverted[4].scheduler_timing.as_mut().unwrap().span;
    std::mem::swap(&mut span.wakeup_ns, &mut span.switch_ns);
    span.switch_ns -= 1;
    assert_eq!(population(&inverted, 100, 110), None);
    // Exactly at the allowed slack the span still counts: a millisecond-level shift changes nothing.
    assert_eq!(
        population(&stretched(4, 1_000_000, 0), 100, 110).unwrap().2,
        180
    );
}
