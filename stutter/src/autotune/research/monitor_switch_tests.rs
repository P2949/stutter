//! The monitoring treatment's per-attempt record.

use std::collections::BTreeSet;

use super::*;

fn mark(off: bool, generation: u64, intervals: u64) -> Mark {
    Mark {
        off,
        generation,
        intervals,
        controller_cpu_ticks: Some(intervals * 2),
    }
}

/// A two-treatment intent and its schedule.
fn study() -> (ResearchIntentV1, Vec<Treatment>) {
    let mut intent = crate::autotune::research::tests::intent();
    intent.tools.truncate(1);
    intent.max_attempts = 8;
    intent.child_study_sha256 = Some("ab".repeat(32));
    intent.factors = vec![ResearchFactor::StutterObservation];
    intent.treatment = Some(crate::autotune::research::TreatmentSpec::Factor(
        ResearchFactor::StutterObservation,
    ));
    let schedule = crate::autotune::research::treatment::treatments_of(&intent)
        .unwrap()
        .unwrap();
    (intent, schedule)
}

/// Sound rows for the whole schedule: generations and intervals only grow.
fn rows(schedule: &[Treatment]) -> Vec<AttemptObservation> {
    let (mut generation, mut intervals) = (0, 0);
    schedule
        .iter()
        .enumerate()
        .map(|(slot, treatment)| {
            let off = *treatment == Treatment::Off;
            generation += u64::from(!off);
            let launch = mark(off, generation, intervals);
            intervals += if off { 0 } else { 10 };
            AttemptObservation {
                slot: slot as u32,
                treatment: *treatment,
                launch,
                seal: mark(off, generation, intervals),
                duration_ms: 60_000,
            }
        })
        .collect()
}

#[test]
fn only_an_exact_sound_record_of_both_sides_names_the_off_attempts() {
    let (intent, schedule) = study();
    let completed: BTreeSet<u32> = (0..schedule.len() as u32).collect();
    let good = rows(&schedule);
    let prove = |rows: &[AttemptObservation], completed: &BTreeSet<u32>| {
        off_slots(&record_bytes(rows).unwrap(), completed, &intent)
    };
    let off = prove(&good, &completed).expect("sound");
    assert!(
        off.iter()
            .all(|slot| schedule[*slot as usize] == Treatment::Off)
    );
    assert!(!off.is_empty() && off.len() < schedule.len());

    // A missing, extra or repeated row.
    assert_eq!(prove(&good[1..], &completed), None);
    let fewer: BTreeSet<u32> = completed.iter().copied().skip(1).collect();
    assert_eq!(prove(&good, &fewer), None);
    let mut twice = good.clone();
    twice.push(good[0]);
    assert_eq!(prove(&twice, &completed), None);
    // Each way one attempt can be unsound.
    let first_off = off.first().copied().unwrap() as usize;
    let broken: [fn(&mut AttemptObservation); 5] = [
        |row| row.launch.off = false,
        |row| row.seal.generation += 1,
        |row| row.seal.intervals += 1,
        |row| row.duration_ms = 0,
        |row| row.seal.controller_cpu_ticks = Some(0),
    ];
    for (index, change) in broken.iter().enumerate() {
        let mut changed = good.clone();
        change(&mut changed[first_off]);
        // The last case only runs backwards where the launch reading was above zero.
        if index == 4 && good[first_off].launch.controller_cpu_ticks == Some(0) {
            continue;
        }
        assert_eq!(prove(&changed, &completed), None, "{index}");
    }
    // Counters running backwards from one attempt to the next.
    let mut backwards = good.clone();
    let last = backwards.len() - 1;
    backwards[last].launch.intervals = 0;
    backwards[last].seal.intervals = u64::from(backwards[last].treatment == Treatment::On);
    assert_eq!(prove(&backwards, &completed), None);
    // An unreadable CPU reading stays unavailable and does not unprove the switch.
    let mut unread = good.clone();
    unread[0].seal.controller_cpu_ticks = None;
    assert!(prove(&unread, &completed).is_some());
}

#[test]
fn the_switch_reports_what_the_session_did_not_what_was_asked() {
    let mut switch = MonitorSwitch::default();
    switch.want_off(true);
    assert!(switch.wanted_off() && !switch.observed().off);
    switch.stopped();
    assert!(switch.observed().off);
    switch.restarted();
    switch.interval();
    switch.failed();
    assert_eq!(
        switch.observed(),
        Observed {
            off: false,
            restarts: 1,
            intervals: 1,
            failed: true
        }
    );
}
