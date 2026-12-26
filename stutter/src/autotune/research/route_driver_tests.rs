use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU64, Ordering},
};

use super::*;
use crate::autotune::research::long_receipt::verify;

#[derive(Default)]
struct Sent {
    phases: Vec<String>,
    stops: u32,
    /// What happened in order: "begin:<phase>" and "tick:<elapsed ms>".
    events: Vec<String>,
}

struct Recording {
    sent: Arc<Mutex<Sent>>,
    available: bool,
    refuse_phase: Option<&'static str>,
    /// Says its phase still owes inputs.
    owes: bool,
}

impl RouteInput for Recording {
    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(Some("e".repeat(64)))
    }

    fn receipt(
        &self,
    ) -> Result<Option<crate::autotune::research::long_receipt::InputReceipt>, &'static str> {
        let names = self.sent.lock().unwrap().phases.clone();
        Ok(Some(
            crate::autotune::research::long_receipt::fixture_input_for(&names),
        ))
    }
    fn available(&self) -> bool {
        self.available
    }
    fn script_sha256(&self) -> String {
        crate::autotune::research::long_receipt::fixture_input_for(
            &route()
                .iter()
                .map(|step| step.phase.clone())
                .collect::<Vec<_>>(),
        )
        .script_sha256
    }
    fn phase_delivered(&self) -> bool {
        !self.owes
    }
    fn begin_phase(&mut self, phase: &str) -> Result<(), &'static str> {
        if self.refuse_phase == Some(phase) {
            return Err("InputRefused");
        }
        let mut sent = self.sent.lock().unwrap();
        sent.phases.push(phase.to_owned());
        sent.events.push(format!("begin:{phase}"));
        Ok(())
    }
    fn tick(&mut self, elapsed_ms: u64) -> Result<(), &'static str> {
        self.sent
            .lock()
            .unwrap()
            .events
            .push(format!("tick:{elapsed_ms}"));
        Ok(())
    }
    fn stop(&mut self) {
        self.sent.lock().unwrap().stops += 1;
    }
}

fn unit() -> LongWorkUnit {
    LongWorkUnit {
        id: "save-a-route-1".into(),
        duration_seconds: 1200,
        definition_sha256: definition_with_helper(),
        route_sha256: super::super::route_driver::schedule_sha256_of(&route()),
        script_sha256: crate::autotune::research::long_receipt::fixture_input_for(
            &route()
                .iter()
                .map(|step| step.phase.clone())
                .collect::<Vec<_>>(),
        )
        .script_sha256,
        helper_sha256: Some("e".repeat(64)),
        destination_sha256: None,
        scene: None,
    }
}

/// The definition of `route()` played by a scriptless input.
fn definition() -> String {
    let script_sha256 = crate::autotune::research::long_receipt::fixture_input_for(
        &route()
            .iter()
            .map(|step| step.phase.clone())
            .collect::<Vec<_>>(),
    )
    .script_sha256;
    definition_sha256_of(&route(), &script_sha256)
}

fn definition_with_helper() -> String {
    let base = definition();
    stutter_core::hash::sha256_hex(
        format!(
            "stutter-long-helper-v1\nbase:{base}\nhelper:{}\n",
            "e".repeat(64)
        )
        .as_bytes(),
    )
}

fn route() -> Vec<RouteStep> {
    [("loading", 120), ("travel", 600), ("combat", 480)]
        .into_iter()
        .map(|(phase, seconds)| RouteStep {
            phase: phase.into(),
            seconds,
        })
        .collect()
}

fn process() -> SessionProcess {
    SessionProcess {
        pid: stutter_core::ids::Pid::new(4242),
        start_ticks: 9,
        uid: 1000,
    }
}

fn driver(available: bool) -> (RouteDriver<Recording>, Arc<Mutex<Sent>>, Arc<AtomicU64>) {
    let sent = Arc::new(Mutex::new(Sent::default()));
    let clock = Arc::new(AtomicU64::new(10_000));
    let shared = clock.clone();
    let millis = clock.clone();
    (
        RouteDriver::new(
            Recording {
                sent: sent.clone(),
                available,
                refuse_phase: None,
                owes: false,
            },
            route(),
            Box::new(move || shared.load(Ordering::SeqCst)),
        )
        .with_millis(Box::new(move || millis.load(Ordering::SeqCst) * 1_000)),
        sent,
        clock,
    )
}

#[test]
fn the_route_is_played_phase_by_phase_on_the_clock_and_the_record_is_what_happened() {
    let (mut driver, sent, clock) = driver(true);
    driver.start(&unit()).unwrap();
    // Nothing starts until the host has attested the game process.
    assert_eq!(driver.poll(), LongProgress::Running);
    assert!(sent.lock().unwrap().phases.is_empty());
    driver.observe_attempt_elapsed_ms(Some(7_000));
    driver.observe_process(Some(process()));
    assert_eq!(driver.poll(), LongProgress::Running);
    assert_eq!(sent.lock().unwrap().phases, ["loading"]);
    // Mid-route: the travel phase has begun, nothing is complete.
    let mut at = 10_000;
    while at < 10_130 {
        at += 2;
        clock.store(at, Ordering::SeqCst);
        driver.observe_attempt_elapsed_ms(Some(7_000 + (at - 10_000) * 1_000));
        assert_eq!(driver.poll(), LongProgress::Running);
    }
    assert_eq!(sent.lock().unwrap().phases, ["loading", "travel"]);
    // Polled within the bound the whole way, the route completes at its true boundaries.
    let record = loop {
        at += 2;
        clock.store(at, Ordering::SeqCst);
        driver.observe_attempt_elapsed_ms(Some(7_000 + (at - 10_000) * 1_000));
        match driver.poll() {
            LongProgress::Running => {}
            LongProgress::Completed(record) => break record,
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(record.started_unix, 10_000);
    assert_eq!(record.ended_unix, 11_200);
    assert_eq!(
        record
            .phases
            .iter()
            .map(|p| (p.name.as_str(), p.started_unix, p.ended_unix))
            .collect::<Vec<_>>(),
        [
            ("loading", 10_000, 10_120),
            ("travel", 10_120, 10_720),
            ("combat", 10_720, 11_200)
        ]
    );
    assert_eq!(record.process, process());
    assert_eq!(
        record
            .phases
            .iter()
            .map(|phase| phase.observed_ms)
            .collect::<Vec<_>>(),
        [[7_000, 127_000], [127_000, 727_000], [727_000, 1_207_000]],
        "phase observation windows retain launch-relative loading time"
    );
    assert!(
        !record.settled,
        "settlement is the host's to attest, never the driver's"
    );
    assert_eq!(record.measurement_started_ms, 7_000);
    assert_eq!(record.measurement_ended_ms, 1_207_000);
    assert_eq!(record.settlement_started_ms, Some(1_207_000));
    assert_eq!(record.settled_at_ms, None);
    assert_eq!(
        sent.lock().unwrap().stops,
        1,
        "the inputs stop when the route ends"
    );
    // Once the host attests settlement, the record is exactly what the verifier accepts.
    let mut attested = *record;
    attested.settled = true;
    attested.settlement_started_ms = Some(attested.measurement_ended_ms);
    attested.settled_at_ms = Some(attested.measurement_ended_ms + 1_000);
    attested.input.as_mut().unwrap().acknowledged_at_ms = attested
        .phases
        .iter()
        .map(|phase| phase.observed_ms[0] + 1_000)
        .collect();
    assert_eq!(verify(&attested, &unit(), 1800), Ok(()));
}

#[test]
fn a_driver_that_cannot_send_input_or_a_route_of_another_length_never_starts() {
    let (mut cannot, _, _) = driver(false);
    assert_eq!(cannot.start(&unit()), Err("BlockedNoLongSessionDriver"));
    let mut shorter = unit();
    shorter.duration_seconds = 1500;
    let (mut mismatch, _, _) = driver(true);
    assert_eq!(
        mismatch.start(&shorter),
        Err("BlockedRouteDoesNotMatchTheUnit")
    );
    // The build's own input is the unavailable one.
    let mut shipped = RouteDriver::new(UnavailableInput, route(), Box::new(|| 0));
    assert_eq!(shipped.start(&unit()), Err("BlockedNoLongSessionDriver"));
}

#[test]
fn losing_or_replacing_the_game_process_ends_the_session_and_stops_the_inputs() {
    let (mut driver, sent, clock) = driver(true);
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    driver.poll();
    // The game process is gone.
    driver.observe_process(None);
    assert_eq!(
        driver.poll(),
        LongProgress::Failed("LongSessionProcessLost")
    );
    assert!(sent.lock().unwrap().stops >= 1);

    // A different process (a restart) is not the same session.
    let (mut other, _, _) = self::driver(true);
    other.start(&unit()).unwrap();
    other.observe_process(Some(process()));
    other.poll();
    other.observe_process(Some(SessionProcess {
        start_ticks: 10,
        ..process()
    }));
    assert_eq!(other.poll(), LongProgress::Failed("LongSessionProcessLost"));
    let _ = clock;
}

#[test]
fn an_input_the_backend_refuses_and_an_abort_both_stop_sending_inputs() {
    let sent = Arc::new(Mutex::new(Sent::default()));
    let clock = Arc::new(AtomicU64::new(0));
    let shared = clock.clone();
    let millis = clock.clone();
    let mut refusing = RouteDriver::new(
        Recording {
            sent: sent.clone(),
            available: true,
            refuse_phase: Some("travel"),
            owes: false,
        },
        route(),
        Box::new(move || shared.load(Ordering::SeqCst)),
    )
    // Both clocks are stepped by hand: a stall of the test process is not a gap in the session.
    .with_millis(Box::new(move || millis.load(Ordering::SeqCst) * 1_000));
    refusing.start(&unit()).unwrap();
    refusing.observe_process(Some(process()));
    refusing.poll();
    let mut at = 0;
    let refused = loop {
        at += 2;
        clock.store(at, Ordering::SeqCst);
        match refusing.poll() {
            LongProgress::Running => {}
            other => break other,
        }
    };
    assert_eq!(refused, LongProgress::Failed("InputRefused"));
    assert!(sent.lock().unwrap().stops >= 1);

    let (mut aborted, sent, _) = driver(true);
    aborted.start(&unit()).unwrap();
    aborted.observe_process(Some(process()));
    aborted.poll();
    aborted.abort().unwrap();
    assert!(sent.lock().unwrap().stops >= 1);
    assert_eq!(
        aborted.poll(),
        LongProgress::Failed("LongSessionNotStarted")
    );
}

#[test]
fn a_silence_longer_than_the_poll_bound_fails_the_session_instead_of_crediting_its_phases() {
    let (mut driver, sent, clock) = driver(true);
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    driver.poll();
    // The controller was away for the whole route: nothing scheduled in that time was delivered.
    clock.store(10_000 + 1_500, Ordering::SeqCst);
    assert_eq!(driver.poll(), LongProgress::Failed("LongSessionInputGap"));
    assert_eq!(sent.lock().unwrap().phases, ["loading"]);
    assert!(sent.lock().unwrap().stops >= 1);
    // A pause exactly at the bound is still one that polling covered.
    let (mut steady, _, clock) = self::driver(true);
    steady.start(&unit()).unwrap();
    steady.observe_process(Some(process()));
    steady.poll();
    clock.store(10_000 + MAX_POLL_GAP_SECONDS, Ordering::SeqCst);
    assert_eq!(steady.poll(), LongProgress::Running);
}

struct StuckKey;
impl RouteInput for StuckKey {
    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(Some("e".repeat(64)))
    }

    fn script_sha256(&self) -> String {
        crate::autotune::research::long_receipt::fixture_input_for(
            &route()
                .iter()
                .map(|step| step.phase.clone())
                .collect::<Vec<_>>(),
        )
        .script_sha256
    }
    fn available(&self) -> bool {
        true
    }
    fn begin_phase(&mut self, _: &str) -> Result<(), &'static str> {
        Ok(())
    }
    fn stop(&mut self) {}
    fn released(&self) -> bool {
        false
    }
}

#[test]
fn a_session_whose_inputs_cannot_be_shown_released_never_completes_clean() {
    let clock = Arc::new(AtomicU64::new(0));
    let shared = clock.clone();
    let millis = clock.clone();
    let mut driver = RouteDriver::new(
        StuckKey,
        route(),
        Box::new(move || shared.load(Ordering::SeqCst)),
    )
    .with_millis(Box::new(move || millis.load(Ordering::SeqCst) * 1_000));
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    driver.poll();
    let mut at = 0;
    let result = loop {
        at += 2;
        clock.store(at, Ordering::SeqCst);
        match driver.poll() {
            LongProgress::Running => {}
            other => break other,
        }
    };
    assert_eq!(result, LongProgress::Failed("LongInputReleaseUnverified"));
    let mut abandoned = RouteDriver::new(StuckKey, route(), Box::new(|| 0));
    abandoned.start(&unit()).unwrap();
    assert!(abandoned.abort().is_err());
}

#[test]
fn a_unit_naming_another_definition_than_the_route_and_its_script_never_starts() {
    let (mut driver, _, _) = driver(true);
    let mut other = unit();
    other.definition_sha256 = "f".repeat(64);
    assert_eq!(driver.start(&other), Err("BlockedRouteDoesNotMatchTheUnit"));
    assert_eq!(driver.definition_sha256(), definition_with_helper());
    driver.start(&unit()).unwrap();
}

#[test]
fn a_unit_with_a_different_phase_or_script_digest_never_starts() {
    let (mut schedule_driver, _, _) = driver(true);
    let mut schedule = unit();
    schedule.route_sha256 = "f".repeat(64);
    assert_eq!(
        schedule_driver.start(&schedule),
        Err("BlockedRouteDoesNotMatchTheUnit")
    );

    let (mut script_driver, _, _) = driver(true);
    let mut script = unit();
    script.script_sha256 = "f".repeat(64);
    assert_eq!(
        script_driver.start(&script),
        Err("BlockedRouteDoesNotMatchTheUnit")
    );
}

/// A phase gets its remaining due steps before the next one begins, and a clock that steps backwards fails the session.
#[test]
fn a_closing_phase_is_ticked_to_its_end_and_a_clock_going_back_fails() {
    let (mut driver, sent, clock) = driver(true);
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    assert_eq!(driver.poll(), LongProgress::Running);
    let mut at = 10_000;
    while at < 10_120 {
        at += 2;
        clock.store(at, Ordering::SeqCst);
        assert_eq!(driver.poll(), LongProgress::Running);
    }
    let events = sent.lock().unwrap().events.clone();
    let travel = events.iter().position(|e| e == "begin:travel").unwrap();
    assert_eq!(events[travel - 1], "tick:120000", "{events:?}");
    clock.store(at - 1, Ordering::SeqCst);
    assert_eq!(
        driver.poll(),
        LongProgress::Failed("LongSessionClockWentBack")
    );
}

#[test]
fn a_phase_with_inputs_still_owed_is_not_credited() {
    let sent: Arc<Mutex<Sent>> = Default::default();
    let clock = Arc::new(AtomicU64::new(10_000));
    let at = clock.clone();
    let mut driver = RouteDriver::new(
        Recording {
            sent: sent.clone(),
            available: true,
            refuse_phase: None,
            owes: true,
        },
        route(),
        Box::new(move || at.load(Ordering::SeqCst)),
    );
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    assert_eq!(driver.poll(), LongProgress::Running);
    let outcome = loop {
        clock.fetch_add(2, Ordering::SeqCst);
        match driver.poll() {
            LongProgress::Running => {}
            other => break other,
        }
    };
    assert_eq!(outcome, LongProgress::Failed("LongInputIncomplete"));
}

/// An input whose helper is a named program: the session is the same only if the same program plays it.
struct Helped(Option<&'static str>);

impl RouteInput for Helped {
    fn available(&self) -> bool {
        true
    }
    fn begin_phase(&mut self, _: &str) -> Result<(), &'static str> {
        Ok(())
    }
    fn helper_sha256(&self) -> Result<Option<String>, &'static str> {
        Ok(self.0.map(str::to_owned))
    }
    fn stop(&mut self) {}
}

#[test]
fn the_helper_that_plays_a_session_is_part_of_the_definition_a_unit_must_carry() {
    let of = |helper| {
        RouteDriver::new(Helped(helper), route(), Box::new(|| 0))
            .definition()
            .unwrap()
    };
    // Without a helper the definition is the route's alone, as before; with one it changes with the program.
    assert_eq!(of(None), definition_sha256_of(&route(), ""));
    assert_ne!(of(Some("aa")), of(None));
    assert_ne!(of(Some("aa")), of(Some("bb")));
    assert_eq!(of(Some("aa")), of(Some("aa")));
}

/// Plays the whole route with the millisecond clock advancing `step_ms` on every read, the second
/// clock following it, having started `offset_ms` into its second. Returns the record and what the input
/// was told.
fn play_from(step_ms: u64, offset_ms: u64) -> (LongSessionRecord, Vec<String>) {
    let (mut driver, sent, clock) = driver(true);
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    let mut ms = 0_u64;
    loop {
        clock.store(10_000 + (offset_ms + ms) / 1_000, Ordering::SeqCst);
        driver.observe_attempt_elapsed_ms(Some(7_000 + ms));
        match driver.poll() {
            LongProgress::Running => {}
            LongProgress::Completed(record) => {
                let events = sent.lock().unwrap().events.clone();
                return (*record, events);
            }
            other => panic!("{other:?} at {ms} ms"),
        }
        ms += step_ms;
        assert!(
            ms <= 1_300_000,
            "the route never completed at {step_ms} ms steps"
        );
    }
}

fn play_in_steps(step_ms: u64) -> (LongSessionRecord, Vec<String>) {
    play_from(step_ms, 0)
}

#[test]
fn a_route_polled_every_half_second_or_every_one_and_a_half_keeps_its_full_measured_duration() {
    for step_ms in [500, 1_500] {
        let (record, events) = play_in_steps(step_ms);
        let measured = record.measurement_ended_ms - record.measurement_started_ms;
        assert!(
            measured >= 1_200_000,
            "{step_ms} ms steps measured only {measured} ms"
        );
        assert_eq!(record.ended_unix - record.started_unix, 1_200);
        assert!(
            record.max_poll_gap_seconds.unwrap() <= MAX_POLL_GAP_SECONDS,
            "{step_ms} ms steps"
        );
        // Each phase is observed back to back from the one before, with no gap or overlap.
        for pair in record.phases.windows(2) {
            assert_eq!(pair[0].observed_ms[1], pair[1].observed_ms[0], "{step_ms}");
        }
        // Within a phase the input is never told time running backwards.
        let mut last = 0_u64;
        for event in &events {
            if event.starts_with("begin:") {
                last = 0;
            } else if let Some(ms) = event.strip_prefix("tick:") {
                let ms: u64 = ms.parse().unwrap();
                assert!(ms >= last, "{step_ms} ms steps: {ms} after {last}");
                last = ms;
            }
        }
    }
}

#[test]
fn a_route_stopped_short_of_its_full_duration_never_completes() {
    let (mut driver, _, clock) = driver(true);
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    for ms in (0..1_199_000_u64).step_by(500) {
        clock.store(10_000 + ms / 1_000, Ordering::SeqCst);
        driver.observe_attempt_elapsed_ms(Some(7_000 + ms));
        assert_eq!(driver.poll(), LongProgress::Running, "at {ms} ms");
    }
}

/// The route's clock counts whole seconds and the scene check counts milliseconds. A route that starts
/// late in a second must not be closed up to a second short of the length the check demands.
#[test]
fn a_route_started_late_in_a_second_is_not_closed_short() {
    for (step_ms, offset_ms) in [(500, 900), (100, 999), (1_500, 700)] {
        let (record, events) = play_from(step_ms, offset_ms);
        let measured = record.measurement_ended_ms - record.measurement_started_ms;
        assert!(
            measured >= 1_200_000,
            "{step_ms} ms steps from +{offset_ms} ms measured only {measured} ms"
        );
        assert_eq!(record.ended_unix - record.started_unix, 1_200);
        let mut last = 0_u64;
        for event in &events {
            if event.starts_with("begin:") {
                last = 0;
            } else if let Some(ms) = event.strip_prefix("tick:") {
                let ms: u64 = ms.parse().unwrap();
                assert!(ms >= last, "{step_ms} ms steps: {ms} after {last}");
                last = ms;
            }
        }
    }
}

#[test]
fn a_gap_of_more_than_two_seconds_fails_even_when_whole_seconds_hide_it() {
    let millis = Arc::new(AtomicU64::new(0));
    for (gap_ms, held) in [(2_000, true), (2_001, false), (2_900, false)] {
        let seconds = millis.clone();
        let stepped = millis.clone();
        // A poll landing late in one second and the next early in the second after next is two seconds by the
        // whole-second clock, however long it really was.
        millis.store(0, Ordering::SeqCst);
        let mut driver = RouteDriver::new(
            Recording {
                sent: Arc::default(),
                available: true,
                refuse_phase: None,
                owes: false,
            },
            route(),
            Box::new(move || 10_000 + seconds.load(Ordering::SeqCst).min(2_000) / 1_000),
        )
        .with_millis(Box::new(move || stepped.load(Ordering::SeqCst)));
        driver.start(&unit()).unwrap();
        driver.observe_process(Some(process()));
        assert_eq!(driver.poll(), LongProgress::Running);
        millis.store(gap_ms, Ordering::SeqCst);
        let expected = if held {
            LongProgress::Running
        } else {
            LongProgress::Failed("LongSessionInputGap")
        };
        assert_eq!(driver.poll(), expected, "{gap_ms} ms");
    }
}

/// Half-second and second-and-a-half polls are timed as they are: the route's ticks and its gap bound follow the
/// millisecond reading, whatever the seconds clock shows.
#[test]
fn the_route_is_timed_and_its_gaps_bounded_in_milliseconds() {
    let (driver, sent, _) = driver(true);
    let millis = Arc::new(AtomicU64::new(700));
    let shared = millis.clone();
    let mut driver = driver.with_millis(Box::new(move || shared.load(Ordering::SeqCst)));
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    assert_eq!(driver.poll(), LongProgress::Running);
    for at in [1_200, 2_700] {
        millis.store(at, Ordering::SeqCst);
        assert_eq!(driver.poll(), LongProgress::Running);
    }
    let events = sent.lock().unwrap().events.clone();
    assert_eq!(
        events[events.len() - 2..],
        ["tick:500".to_owned(), "tick:2000".to_owned()],
        "{events:?}"
    );
    // One millisecond over the bound, while the seconds clock has not moved at all.
    millis.store(2_700 + MAX_POLL_GAP_SECONDS * 1_000 + 1, Ordering::SeqCst);
    assert_eq!(driver.poll(), LongProgress::Failed("LongSessionInputGap"));
}

/// A clock that advances on every read shows what one poll uses: exactly one millisecond reading.
#[test]
fn a_poll_takes_one_millisecond_reading() {
    let (driver, _, _) = driver(true);
    let reads = Arc::new(AtomicU64::new(0));
    let shared = reads.clone();
    let mut driver = driver.with_millis(Box::new(move || {
        shared.fetch_add(1, Ordering::SeqCst) * 400
    }));
    driver.start(&unit()).unwrap();
    driver.observe_process(Some(process()));
    let before = reads.load(Ordering::SeqCst);
    for poll in 1..=4 {
        assert_eq!(driver.poll(), LongProgress::Running);
        assert_eq!(reads.load(Ordering::SeqCst) - before, poll);
    }
}
