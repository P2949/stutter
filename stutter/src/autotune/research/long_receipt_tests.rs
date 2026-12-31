use super::*;

const WINDOW: u32 = 30 * 60;

fn unit() -> LongWorkUnit {
    LongWorkUnit {
        id: "save-12-route-a".into(),
        duration_seconds: 25 * 60,
        definition_sha256: "ab".repeat(32),
        route_sha256: super::super::route_driver::schedule_sha256_of(&[
            super::super::route_driver::RouteStep {
                phase: "loading".into(),
                seconds: 120,
            },
            super::super::route_driver::RouteStep {
                phase: "travel".into(),
                seconds: 18 * 60,
            },
            super::super::route_driver::RouteStep {
                phase: "combat".into(),
                seconds: 6 * 60,
            },
        ]),
        script_sha256: fixture_input(3).script_sha256,
        helper_sha256: Some("e".repeat(64)),
        destination_sha256: None,
        scene: None,
    }
}

/// A complete session of the unit: 26 minutes in three phases that cover it.
fn record() -> LongSessionRecord {
    let start = 10_000;
    let mut record = LongSessionRecord {
        unit_id: unit().id,
        definition_sha256: unit().definition_sha256,
        started_unix: start,
        ended_unix: start + 26 * 60,
        measurement_started_ms: 0,
        measurement_ended_ms: 26 * 60 * 1_000,
        settlement_started_ms: Some(26 * 60 * 1_000),
        settled_at_ms: Some(26 * 60 * 1_000 + 5_000),
        process: SessionProcess {
            pid: stutter_core::ids::Pid::new(4242),
            start_ticks: 99,
            uid: 1000,
        },
        phases: vec![
            Phase {
                name: "loading".into(),
                started_unix: start,
                ended_unix: start + 120,
                observed_ms: [0, 120_000],
            },
            Phase {
                name: "travel".into(),
                started_unix: start + 120,
                ended_unix: start + 20 * 60,
                observed_ms: [120_000, 20 * 60 * 1_000],
            },
            Phase {
                name: "combat".into(),
                started_unix: start + 20 * 60,
                ended_unix: start + 26 * 60,
                observed_ms: [20 * 60 * 1_000, 26 * 60 * 1_000],
            },
        ],
        max_poll_gap_seconds: Some(1),
        input: Some(fixture_input(3)),
        settled: true,
        display_sha256: Some("9".repeat(64)),
        runtime: None,
        scene: None,
    };
    // One acknowledgement a second into each phase, on the helper's own clock.
    record.input.as_mut().unwrap().acknowledged_at_ms = record
        .phases
        .iter()
        .map(|phase| phase.observed_ms[0] + 1_000)
        .collect();
    record
}

#[test]
fn a_complete_settled_session_of_the_authorized_unit_inside_its_window_verifies() {
    assert_eq!(verify(&record(), &unit(), WINDOW), Ok(()));
}

#[test]
fn measurement_and_restoration_boundaries_are_explicit_and_replayed() {
    let mut shifted_measurement = record();
    shifted_measurement.measurement_started_ms += 1;
    assert_eq!(
        verify(&shifted_measurement, &unit(), WINDOW),
        Err("LongSessionMeasurementStartMismatch")
    );

    let mut missing_restoration = record();
    missing_restoration.settlement_started_ms = None;
    assert_eq!(
        verify(&missing_restoration, &unit(), WINDOW),
        Err("LongSessionRestorationBoundaryMissing")
    );

    let mut missing_restoration_end = record();
    missing_restoration_end.settled_at_ms = None;
    assert_eq!(
        verify(&missing_restoration_end, &unit(), WINDOW),
        Err("LongSessionRestorationBoundaryMissing")
    );

    let mut early_restoration = record();
    early_restoration.settlement_started_ms = Some(early_restoration.measurement_ended_ms - 1);
    assert_eq!(
        verify(&early_restoration, &unit(), WINDOW),
        Err("LongSessionRestorationBoundaryInconsistent")
    );

    let mut late_restoration = record();
    late_restoration.settled_at_ms = Some(u64::from(WINDOW) * 1_000 + 1);
    assert_eq!(
        verify(&late_restoration, &unit(), WINDOW),
        Err("LongSessionOutlastedTheAuthorizedWindow")
    );
}

#[test]
fn the_session_replays_the_helper_and_destination_the_work_unit_froze() {
    let destination = "d".repeat(64);
    let mut unit = unit();
    unit.helper_sha256 = Some("e".repeat(64));
    unit.destination_sha256 = Some(destination.clone());
    let mut receipt = record();
    receipt.input.as_mut().unwrap().destination_sha256 = Some(destination);
    assert_eq!(verify(&receipt, &unit, WINDOW), Ok(()));

    receipt.input.as_mut().unwrap().helper_sha256 = "f".repeat(64);
    assert_eq!(
        verify(&receipt, &unit, WINDOW),
        Err("LongSessionInputBindingMismatch")
    );
    receipt.input.as_mut().unwrap().helper_sha256 = "e".repeat(64);
    receipt.input.as_mut().unwrap().destination_sha256 = Some("a".repeat(64));
    assert_eq!(
        verify(&receipt, &unit, WINDOW),
        Err("LongSessionInputBindingMismatch")
    );
}

#[test]
fn the_frozen_script_and_acknowledgement_transcript_are_replayed() {
    let mut changed_key = record();
    changed_key.input.as_mut().unwrap().script[0].steps[0].key =
        crate::autotune::research::scripted_input::Key::A;
    assert_eq!(
        verify(&changed_key, &unit(), WINDOW),
        Err("LongSessionTranscriptInconsistent")
    );

    let mut changed_transcript = record();
    changed_transcript.input.as_mut().unwrap().transcript_sha256 = "f".repeat(64);
    assert_eq!(
        verify(&changed_transcript, &unit(), WINDOW),
        Err("LongSessionTranscriptInconsistent")
    );

    let mut changed_schedule = record();
    changed_schedule.input.as_mut().unwrap().script[1].steps[0].at_ms = 19 * 60 * 1_000;
    changed_schedule.input.as_mut().unwrap().script_sha256 =
        crate::autotune::research::scripted_input::script_sha256_of(
            &changed_schedule.input.as_ref().unwrap().script,
        );
    assert_eq!(
        verify(&changed_schedule, &unit(), WINDOW),
        Err("LongSessionTranscriptInconsistent")
    );

    let mut wrong_unit = unit();
    wrong_unit.script_sha256 = "f".repeat(64);
    assert_eq!(
        verify(&record(), &wrong_unit, WINDOW),
        Err("LongSessionDefinitionComponentsDiffer")
    );
}

#[test]
fn every_way_a_record_can_fail_to_stand_for_the_session_is_its_own_refusal() {
    let refused = |edit: &dyn Fn(&mut LongSessionRecord), expected: &'static str| {
        let mut bad = record();
        edit(&mut bad);
        assert_eq!(verify(&bad, &unit(), WINDOW), Err(expected));
    };
    // Another unit, or one whose definition (save, route, conditions) differs.
    refused(
        &|r| r.unit_id = "other".into(),
        "LongSessionNotTheAuthorizedUnit",
    );
    refused(
        &|r| r.definition_sha256 = "cd".repeat(32),
        "LongSessionNotTheAuthorizedUnit",
    );
    // The benchmark's few minutes are not the route; time cannot run backwards.
    refused(
        &|r| r.ended_unix = r.started_unix + 300,
        "LongSessionShorterThanTheUnit",
    );
    refused(
        &|r| r.ended_unix = r.started_unix - 1,
        "LongSessionTimeReversed",
    );
    // Past the authorized window.
    refused(
        &|r| {
            r.ended_unix = r.started_unix + u64::from(WINDOW) + 1;
            r.phases.last_mut().unwrap().ended_unix = r.ended_unix;
        },
        "LongSessionOutlastedTheAuthorizedWindow",
    );
    refused(
        &|r| r.process.pid = stutter_core::ids::Pid::new(0),
        "LongSessionProcessNotIdentified",
    );
    refused(
        &|r| r.process.start_ticks = 0,
        "LongSessionProcessNotIdentified",
    );
    refused(&|r| r.settled = false, "LongSessionNotSettled");
    // Phases that overlap, run past the end, or leave most of the session unobserved.
    refused(
        &|r| r.phases[1].started_unix -= 10,
        "LongSessionPhasesInconsistent",
    );
    refused(
        &|r| r.phases[2].ended_unix = r.ended_unix + 1,
        "LongSessionPhasesInconsistent",
    );
    // A phase observed much shorter than planned, or observed to begin before the one before it closed.
    refused(
        &|r| r.phases[1].observed_ms[1] -= 60_000,
        "LongSessionPhaseTimingInconsistent",
    );
    refused(
        &|r| r.phases[1].observed_ms[0] -= 1,
        "LongSessionPhaseTimingInconsistent",
    );
    refused(
        &|r| {
            r.phases.truncate(1);
            r.measurement_ended_ms = r.phases[0].observed_ms[1];
        },
        "LongSessionMostlyUnobserved",
    );
    refused(&|r| r.phases.clear(), "LongSessionPhasesInconsistent");
}

#[test]
fn this_build_has_no_driver_and_says_so_instead_of_running_the_benchmark() {
    let mut driver = UnavailableDriver;
    assert_eq!(driver.start(&unit()), Err("BlockedNoLongSessionDriver"));
    assert_eq!(
        driver.poll(),
        LongProgress::Failed("BlockedNoLongSessionDriver")
    );
    assert!(driver.abort().is_ok());
}

/// A scripted driver, to show the lifecycle a real one follows and that its output is judged only by
/// the verifier, not by what the driver claims.
struct Scripted(Option<LongProgress>);

impl LongSessionDriver for Scripted {
    fn check(
        &mut self,
        _: &crate::autotune::research::long_session::LongWorkUnit,
    ) -> Result<(), &'static str> {
        Ok(())
    }
    fn start(&mut self, _unit: &LongWorkUnit) -> Result<(), &'static str> {
        Ok(())
    }
    fn poll(&mut self) -> LongProgress {
        self.0.take().unwrap_or(LongProgress::Running)
    }
    fn abort(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

#[test]
fn a_drivers_completed_session_is_accepted_only_through_the_verifier() {
    let mut honest = Scripted(Some(LongProgress::Completed(Box::new(record()))));
    honest.start(&unit()).unwrap();
    let LongProgress::Completed(done) = honest.poll() else {
        panic!("expected a completed session")
    };
    assert_eq!(verify(&done, &unit(), WINDOW), Ok(()));
    // A driver that claims completion of a session it cut short is caught by the verifier.
    let mut short = record();
    short.ended_unix = short.started_unix + 300;
    short.phases = vec![Phase {
        name: "load".into(),
        started_unix: short.started_unix,
        ended_unix: short.ended_unix,
        observed_ms: [(short.started_unix) * 1_000, (short.ended_unix) * 1_000],
    }];
    let mut cheat = Scripted(Some(LongProgress::Completed(Box::new(short))));
    let LongProgress::Completed(claimed) = cheat.poll() else {
        panic!("expected a completed session")
    };
    assert_eq!(
        verify(&claimed, &unit(), WINDOW),
        Err("LongSessionShorterThanTheUnit")
    );
}

#[test]
fn a_session_must_show_how_closely_its_route_was_watched() {
    let mut unproven = record();
    unproven.max_poll_gap_seconds = None;
    assert_eq!(
        verify(&unproven, &unit(), WINDOW),
        Err("LongSessionDeliveryUnproven")
    );
    let mut gappy = record();
    gappy.max_poll_gap_seconds =
        Some(crate::autotune::research::route_driver::MAX_POLL_GAP_SECONDS + 1);
    assert_eq!(verify(&gappy, &unit(), WINDOW), Err("LongSessionInputGap"));
    let mut at_bound = record();
    at_bound.max_poll_gap_seconds =
        Some(crate::autotune::research::route_driver::MAX_POLL_GAP_SECONDS);
    assert_eq!(verify(&at_bound, &unit(), WINDOW), Ok(()));
}

#[test]
fn a_helpers_receipt_must_place_its_acknowledgements_in_the_phases() {
    let with = |phase_acknowledged: Vec<u32>| {
        let mut r = record();
        let mut input = fixture_input(3);
        input.script[2].steps.clear();
        input.script_sha256 = super::super::scripted_input::script_sha256_of(&input.script);
        input.transcript_sha256 = super::super::scripted_input::seat_socket_sink::chain(
            &super::super::scripted_input::seat_socket_sink::chain(
                "",
                1,
                input.script[0].steps[0].key,
                false,
            ),
            2,
            input.script[1].steps[0].key,
            false,
        );
        input.acknowledged = 2;
        input.phase_acknowledged = phase_acknowledged;
        input.acknowledged_at_ms = vec![
            r.phases[0].observed_ms[0] + 1_000,
            r.phases[1].observed_ms[0] + 1_000,
        ];
        let mut unit = unit();
        unit.script_sha256 = input.script_sha256.clone();
        r.input = Some(input);
        verify(&r, &unit, WINDOW)
    };
    assert_eq!(with(vec![1, 2, 2]), Ok(()));
    // Too few phases, a count going back, and more than were ever acknowledged.
    for wrong in [vec![1, 2], vec![2, 1, 2], vec![1, 2, 3]] {
        assert_eq!(with(wrong), Err("LongSessionInputReceiptInvalid"));
    }
}

/// The acknowledgements a phase owns must fall inside that phase's observed window under one clock offset: a receipt
/// whose acknowledgements cannot be laid over the phases at any single offset does not describe the route that was played.
#[test]
fn acknowledgements_that_cannot_be_laid_over_the_phases_at_one_offset_are_refused() {
    let phased = |acks: [u64; 3]| {
        let mut ok = record();
        let input = ok.input.as_mut().unwrap();
        input.acknowledged_at_ms = acks.to_vec();
        ok
    };
    // One ack at each phase's due time, on a clock that started 5 s earlier than the route's.
    let [begun, middle, last] = [
        record().phases[0].observed_ms[0] + 5_000,
        record().phases[1].observed_ms[0] + 5_000,
        record().phases[2].observed_ms[0] + 5_000,
    ];
    assert_eq!(
        verify(&phased([begun, middle, last]), &unit(), WINDOW),
        Ok(())
    );
    // The second phase's acknowledgement arrives far later than the route could have taken to reach it.
    assert_eq!(
        verify(
            &phased([begun, begun + 3_000_000, last + 3_000_000]),
            &unit(),
            WINDOW
        ),
        Err("LongSessionAckTimelineInconsistent")
    );
    // Every acknowledgement arrives together, as if the route had not been played over its length.
    assert_eq!(
        verify(&phased([begun, begun, begun]), &unit(), WINDOW),
        Err("LongSessionAckTimelineInconsistent")
    );
}

/// More acknowledgements than the receipt can time are refused outright, not accepted on a timed prefix.
#[test]
fn a_session_with_more_acknowledgements_than_can_be_timed_is_refused_not_truncated() {
    let mut over = record();
    let input = over.input.as_mut().unwrap();
    input.acknowledged = MAX_ACK_TIMES as u32 + 1;
    input.acknowledged_at_ms = (0..MAX_ACK_TIMES as u64).collect();
    input.phase_acknowledged = vec![1, 2, MAX_ACK_TIMES as u32 + 1];
    assert_eq!(
        verify(&over, &unit(), WINDOW),
        Err("LongSessionAckEvidenceOverflow")
    );
}

/// Every transition the frozen script owns is due at its own `at_ms` into its phase (releases at the phase boundary or the end), and
/// an acknowledgement may be at most `MAX_STEP_LATENESS_MS` late under the one clock offset: a phase-wide window is not enough.
#[test]
fn each_transition_must_be_acknowledged_when_it_was_due_whatever_the_digests_say() {
    let phased = |edit: &dyn Fn(&mut Vec<u64>)| {
        let mut ok = record();
        let begun: Vec<u64> = ok.phases.iter().map(|p| p.observed_ms[0] + 5_000).collect();
        let input = ok.input.as_mut().unwrap();
        input.acknowledged_at_ms = begun;
        edit(&mut input.acknowledged_at_ms);
        ok
    };
    let late = super::super::scripted_input::MAX_STEP_LATENESS_MS;
    assert_eq!(verify(&phased(&|_| {}), &unit(), WINDOW), Ok(()));
    // Late by exactly the allowed lateness is on time; one millisecond more is not.
    assert_eq!(
        verify(&phased(&|times| times[1] += late), &unit(), WINDOW),
        Ok(())
    );
    assert_eq!(
        verify(&phased(&|times| times[1] += late + 1), &unit(), WINDOW),
        Err("LongSessionAckTimelineInconsistent")
    );
    // Early relative to the other transitions' offset cannot be hidden inside its phase.
    assert_eq!(
        verify(&phased(&|times| times[0] += 10_000), &unit(), WINDOW),
        Err("LongSessionAckTimelineInconsistent")
    );
    // Missing, extra and unordered times are refused.
    assert_eq!(
        verify(
            &phased(&|times| {
                times.pop();
            }),
            &unit(),
            WINDOW
        ),
        Err("LongSessionInputReceiptInvalid")
    );
    assert_eq!(
        verify(&phased(&|times| times.swap(1, 2)), &unit(), WINDOW),
        Err("LongSessionInputReceiptInvalid")
    );
}
