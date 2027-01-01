use std::time::Duration;

use super::*;

fn reading(cpu: i32, gpu: i32) -> ThermalReading {
    ThermalReading {
        cpu_mc: Some(cpu),
        gpu_mc: Some(gpu),
        ..Default::default()
    }
}

fn band() -> ThermalBand {
    ThermalBand {
        cpu_low_mc: 50_000,
        cpu_high_mc: 52_000,
        gpu_low_mc: 45_000,
        gpu_high_mc: 46_000,
        tolerance_mc: 4_000,
        cpu_sensor: None,
        gpu_sensor: None,
        cpu_policy: None,
        tuning_owners: None,
        cpu_limit_mc: None,
        gpu_limit_mc: None,
    }
}

fn gate() -> ThermalGate {
    let budget = StabilizationBudget::new(Duration::from_secs(600), 3, 1_000).unwrap();
    ThermalGate::new(Some(band()), budget)
}

const NO_LIMITS: ThermalReading = ThermalReading {
    cpu_mc: None,
    gpu_mc: None,
    gpu_busy_percent: None,
    gpu_power_mw: None,
    cpu_sensor: None,
    gpu_sensor: None,
    cpu_policy: None,
    oom_kills: None,
    tuning_owners: None,
    cpu_busy_ticks: None,
    cpu_total_ticks: None,
    game_cpu_ticks: None,
};

fn at(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn a_budget_cannot_be_unbounded_or_trivially_steady() {
    assert!(StabilizationBudget::new(Duration::ZERO, 3, 1_000).is_none());
    assert!(StabilizationBudget::new(at(60), 1, 1_000).is_none());
    assert!(StabilizationBudget::new(at(60), 3, -1).is_none());
}

#[test]
fn a_host_inside_the_band_is_admitted_only_once_it_is_steady() {
    let mut gate = gate();
    assert_eq!(
        gate.observe(reading(51_000, 45_500), NO_LIMITS, at(0)),
        Admission::Wait
    );
    assert_eq!(
        gate.observe(reading(51_200, 45_500), NO_LIMITS, at(5)),
        Admission::Wait
    );
    assert_eq!(
        gate.observe(reading(51_300, 45_600), NO_LIMITS, at(10)),
        Admission::Admit
    );
}

#[test]
fn a_hot_host_waits_and_is_admitted_after_it_cools() {
    let mut gate = gate();
    for (seconds, cpu) in [(0, 70_000), (30, 64_000), (60, 58_000)] {
        assert_eq!(
            gate.observe(reading(cpu, 45_500), NO_LIMITS, at(seconds)),
            Admission::Wait
        );
    }
    for seconds in [90, 120, 150] {
        let seen = gate.observe(reading(53_000, 45_500), NO_LIMITS, at(seconds));
        assert_eq!(
            seen,
            if seconds == 150 {
                Admission::Admit
            } else {
                Admission::Wait
            }
        );
    }
}

#[test]
fn a_host_that_never_settles_is_deferred_at_the_budget_and_not_before() {
    let mut gate = gate();
    assert_eq!(
        gate.observe(reading(70_000, 45_500), NO_LIMITS, at(599)),
        Admission::Wait
    );
    assert_eq!(
        gate.observe(reading(70_000, 45_500), NO_LIMITS, at(600)),
        Admission::Defer(Deferral::DidNotSettle)
    );
}

#[test]
fn an_unreadable_or_missing_sensor_is_never_read_as_cool() {
    let mut gate = gate();
    let mut missing = reading(51_000, 45_500);
    missing.gpu_mc = None;
    assert_eq!(
        gate.observe(missing, NO_LIMITS, at(0)),
        Admission::Defer(Deferral::SensorUnavailable)
    );
}

#[test]
fn a_reading_near_the_sensors_own_critical_limit_is_deferred_not_waited_on() {
    let mut gate = gate();
    let limits = reading(100_000, 110_000);
    assert_eq!(
        gate.observe(reading(96_000, 45_500), limits, at(0)),
        Admission::Defer(Deferral::NearCriticalLimit)
    );
    // Without a stated limit the fixed ceiling applies.
    assert_eq!(
        gate.observe(reading(51_000, 100_000), NO_LIMITS, at(1)),
        Admission::Defer(Deferral::NearCriticalLimit)
    );
}

#[test]
fn a_host_colder_than_the_band_is_deferred_because_waiting_cannot_warm_it() {
    let mut gate = gate();
    assert_eq!(
        gate.observe(reading(30_000, 45_500), NO_LIMITS, at(0)),
        Admission::Defer(Deferral::BelowBand)
    );
}

#[test]
fn a_changed_sensor_restarts_steadiness() {
    let mut gate = gate();
    let mut first = reading(51_000, 45_500);
    first.cpu_sensor = Some(1);
    let mut other = first;
    other.cpu_sensor = Some(2);
    assert_eq!(gate.observe(first, NO_LIMITS, at(0)), Admission::Wait);
    assert_eq!(gate.observe(first, NO_LIMITS, at(5)), Admission::Wait);
    // A third reading from another sensor is the first of a new series, not the steady third of the old one.
    assert_eq!(gate.observe(other, NO_LIMITS, at(10)), Admission::Wait);
}

/// A45-10: a band frozen on identified sensors is satisfied only by readings from those sensors, however close the
/// temperatures are; a band without identities (frozen before they were bound) keeps its temperature-only meaning.
#[test]
fn a_band_that_names_its_sensors_defers_a_reading_from_another_sensor() {
    let budget = StabilizationBudget::new(Duration::from_secs(600), 3, 1_000).unwrap();
    let bound = ThermalBand {
        cpu_sensor: Some(11),
        gpu_sensor: Some(22),
        ..band()
    };
    let from = |cpu_id, gpu_id| ThermalReading {
        cpu_sensor: Some(cpu_id),
        gpu_sensor: Some(gpu_id),
        ..reading(51_000, 45_500)
    };
    let mut gate = ThermalGate::new(Some(bound), budget);
    assert_eq!(
        gate.observe(from(11, 99), NO_LIMITS, at(0)),
        Admission::Defer(Deferral::SensorUnavailable)
    );
    assert_eq!(
        gate.observe(from(99, 22), NO_LIMITS, at(1)),
        Admission::Defer(Deferral::SensorUnavailable)
    );
    assert_eq!(
        gate.observe(from(11, 22), NO_LIMITS, at(2)),
        Admission::Wait
    );
    // An unidentified reading cannot satisfy an identified band.
    assert_eq!(
        gate.observe(reading(51_000, 45_500), NO_LIMITS, at(3)),
        Admission::Defer(Deferral::SensorUnavailable)
    );
    // The legacy band is unchanged.
    let mut legacy = ThermalGate::new(Some(band()), budget);
    assert_eq!(
        legacy.observe(from(7, 8), NO_LIMITS, at(0)),
        Admission::Wait
    );
}

/// A45-09: steadiness needs readings actually spaced apart in time; polls milliseconds apart are one moment, not a host that
/// held still.
#[test]
fn readings_taken_at_the_same_moment_do_not_make_the_host_steady() {
    let mut budget = StabilizationBudget::new(Duration::from_secs(600), 3, 1_000).unwrap();
    budget.steady_spacing = Duration::from_secs(5);
    let mut gate = ThermalGate::new(Some(band()), budget);
    let steady = reading(51_000, 45_500);
    for _ in 0..10 {
        assert_eq!(gate.observe(steady, NO_LIMITS, at(0)), Admission::Wait);
    }
    assert_eq!(gate.observe(steady, NO_LIMITS, at(5)), Admission::Wait);
    assert_eq!(gate.observe(steady, NO_LIMITS, at(10)), Admission::Admit);
    // The production budget spaces its readings too.
    assert!(SETTLE_BUDGET.steady_spacing >= Duration::from_secs(1));
}

/// Admission can be some time old when the attempt is dispatched: the dispatch looks once more, and a machine that has
/// become unreadable, hot or near a limit is refused there.
#[test]
fn the_dispatch_looks_again_and_refuses_a_machine_that_changed_since_admission() {
    let gate = gate();
    assert_eq!(gate.recheck(reading(51_000, 45_500), NO_LIMITS), None);
    assert_eq!(
        gate.recheck(reading(60_000, 45_500), NO_LIMITS),
        Some(Deferral::DidNotSettle)
    );
    assert_eq!(
        gate.recheck(ThermalReading::default(), NO_LIMITS),
        Some(Deferral::SensorUnavailable)
    );
    let limits = reading(90_000, 50_000);
    assert_eq!(
        gate.recheck(reading(51_000, 49_000), limits),
        Some(Deferral::NearCriticalLimit)
    );
    // A band that names its sensors refuses another sensor at dispatch too.
    let mut named = band();
    named.cpu_sensor = Some(7);
    let gate = ThermalGate::new(
        Some(named),
        StabilizationBudget::new(Duration::from_secs(600), 3, 1_000).unwrap(),
    );
    assert_eq!(
        gate.recheck(reading(51_000, 45_500), NO_LIMITS),
        Some(Deferral::SensorUnavailable)
    );
}

/// The dispatch-time check uses the same lower bound and the same limits as the admission (A46-08, A47-03): a machine
/// that cooled below the band, or whose limits are not the frozen ones, is refused at the last moment too.
#[test]
fn the_dispatch_recheck_refuses_a_cold_machine_and_changed_limits_like_the_admission() {
    let band = ThermalBand {
        cpu_low_mc: 50_000,
        cpu_high_mc: 52_000,
        gpu_low_mc: 45_000,
        gpu_high_mc: 46_000,
        tolerance_mc: 4_000,
        cpu_sensor: None,
        gpu_sensor: None,
        cpu_policy: None,
        tuning_owners: None,
        cpu_limit_mc: Some(95_000),
        gpu_limit_mc: Some(100_000),
    };
    let reading = |cpu: i32, gpu: i32| ThermalReading {
        cpu_mc: Some(cpu),
        gpu_mc: Some(gpu),
        ..Default::default()
    };
    let gate = ThermalGate::new(Some(band), SETTLE_BUDGET);
    let frozen = reading(95_000, 100_000);
    assert_eq!(gate.recheck(reading(51_000, 45_500), frozen), None);
    assert_eq!(
        gate.recheck(reading(40_000, 45_500), frozen),
        Some(Deferral::BelowBand)
    );
    assert_eq!(
        gate.recheck(reading(51_000, 30_000), frozen),
        Some(Deferral::BelowBand)
    );
    assert_eq!(
        gate.recheck(reading(51_000, 45_500), reading(90_000, 100_000)),
        Some(Deferral::SensorUnavailable)
    );
    assert_eq!(
        gate.recheck(reading(60_000, 45_500), frozen),
        Some(Deferral::DidNotSettle)
    );
}
