use super::*;

#[test]
fn fixture_action_windows_replay_controller_measurement_boundary_crossings() {
    use crate::autotune::research::{child_verify::AttemptProcess, treatment::Treatment};
    let schedule = vec![
        Treatment::Off,
        Treatment::On,
        Treatment::On,
        Treatment::Off,
        Treatment::Off,
        Treatment::On,
        Treatment::On,
        Treatment::Off,
    ];
    let processes: Vec<_> = (0..schedule.len() as u32)
        .map(|slot| AttemptProcess {
            slot,
            pid: attempt_process(slot).pid,
            start_ticks: attempt_process(slot).start_ticks,
            uid: attempt_process(slot).uid,
            started_unix: 5_000,
            completed_unix: 6_200,
        })
        .collect();
    let receipts: Vec<_> = processes
        .iter()
        .filter(|process| schedule[process.slot as usize] == Treatment::On)
        .map(|process| {
            let slot = process.slot;
            let applied_unix = 5_101 + 10 * u64::from(slot);
            let settled_unix = 5_401 + 10 * u64::from(slot);
            let measure_from_unix = applied_unix + 9;
            let measure_until_unix = settled_unix - 11;
            let [applied_clock, settled_clock] = super::super::latency_fixtures::gate_clocks(
                (101 + 10 * u64::from(slot)) * 1_000,
                (401 + 10 * u64::from(slot)) * 1_000,
                5_000,
            );
            serde_json::json!({
                "pid": process.pid, "start_ticks": process.start_ticks,
                "applied_unix": applied_unix, "settled_unix": settled_unix,
                "measure_from_unix": measure_from_unix, "measure_until_unix": measure_until_unix,
                "applied_clock": applied_clock, "settled_clock": settled_clock,
                "measure_from_clock": super::super::latency_fixtures::gate_boundary_clocks(measure_from_unix, 5_000),
                "measure_until_clock": super::super::latency_fixtures::gate_boundary_clocks(measure_until_unix, 5_000),
            })
        })
        .collect();
    let windows: Vec<_> = processes
        .iter()
        .map(|process| {
            super::latency_fixtures::fixture_window(
                attempt_process(process.slot),
                process.slot,
                5_000,
                6_200,
                if schedule[process.slot as usize] == Treatment::On {
                    1_500_000
                } else {
                    20_000_000
                },
            )
        })
        .collect();
    let first = &receipts[0];
    let boundaries = crate::autotune::research::action_epochs::gate_clock_boundaries(first)
        .expect("receipt has valid controller crossings");
    let range = crate::autotune::research::action_epochs::treated_interval(first)
        .expect("receipt has a treated interval");
    let on = windows
        .iter()
        .find(|window| window.attempt == Some(1))
        .unwrap();
    assert!(
        crate::autotune::research::action_epochs::population_with_gate_boundaries(
            &on.epochs,
            range.0,
            range.1,
            &boundaries,
        )
        .is_some(),
        "source epochs do not intersect controller boundary clocks"
    );
    assert!(crate::autotune::research::resident_observer::guard_events::guards_over_with_gate_boundaries(
        &on.guard_events,
        on.target.pid.as_u32(),
        range.0,
        range.1,
        &boundaries,
    ).is_some(), "guard events do not intersect controller boundary clocks");
    let result = crate::autotune::research::driver_attempts::resident::latency_document(
        &schedule, &processes, &receipts, &windows,
    );
    assert!(
        result.is_some(),
        "boundary evidence did not join the source windows"
    );
}
