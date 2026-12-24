use std::{
    sync::{
        Arc, Mutex,
        mpsc::{Receiver, Sender, channel},
    },
    time::{Duration, Instant},
};

use super::*;
use crate::autotune::sensors::{SensorHealth, SensorScope};

/// A sensor whose reads wait to be let go, and which records what is done to it.
struct Stuck {
    id: &'static str,
    hold: Option<Receiver<()>>,
    log: Arc<Mutex<Vec<&'static str>>>,
}

impl Sensor for Stuck {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: self.id,
            cost: SensorCost::Cheap,
            scope: SensorScope::System,
            requires: "nothing",
        }
    }
    fn probe(&self) -> Availability {
        Availability::Available
    }
    fn start(&mut self) -> Result<(), String> {
        self.log.lock().unwrap().push("start");
        Ok(())
    }
    fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
        if let Some(hold) = &self.hold {
            let _ = hold.recv();
        }
        self.log.lock().unwrap().push("read");
        SensorReading {
            sensor: self.id.into(),
            monotonic_ns,
            scope: SensorScope::System,
            quality: ObjectiveSignalQuality::Direct,
            values: Default::default(),
            lost: 0,
            provenance: "fake".into(),
        }
    }
    fn health(&self) -> SensorHealth {
        SensorHealth::Healthy
    }
    fn stop(&mut self) {
        self.log.lock().unwrap().push("stop");
    }
}

type Log = Arc<Mutex<Vec<&'static str>>>;

fn stuck_beside_quick() -> (SensorRegistry, Sender<()>, Log) {
    let (release, hold) = channel();
    let log = Log::default();
    let mut registry = SensorRegistry {
        deadline: Duration::from_millis(200),
        ..SensorRegistry::default()
    };
    registry.register(Box::new(Stuck {
        id: "a_stuck",
        hold: Some(hold),
        log: log.clone(),
    }));
    registry.register(Box::new(Stuck {
        id: "b_quick",
        hold: None,
        log: Log::default(),
    }));
    for id in ["a_stuck", "b_quick"] {
        registry.activate(id, 0).unwrap();
    }
    log.lock().unwrap().clear();
    (registry, release, log)
}

fn lost(readings: &[SensorReading]) -> Vec<(&str, u64)> {
    readings
        .iter()
        .map(|reading| (reading.sensor.as_str(), reading.lost))
        .collect()
}

/// Waits for the released read to come back, then returns that round's readings.
fn round_after_return(registry: &mut SensorRegistry, log: &Log) -> Vec<SensorReading> {
    let begun = Instant::now();
    while !log.lock().unwrap().contains(&"read") {
        assert!(begun.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    loop {
        let readings = registry.sample_all(30);
        if readings.iter().all(|reading| reading.lost == 0) {
            return readings;
        }
        assert!(begun.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_read_that_does_not_return_holds_neither_the_round_nor_the_other_sensors() {
    let (mut registry, release, log) = stuck_beside_quick();
    let begun = Instant::now();
    for round in [10, 20] {
        let readings = registry.sample_all(round);
        assert_eq!(lost(&readings), [("a_stuck", 1), ("b_quick", 0)]);
        assert_eq!(readings[0].quality, ObjectiveSignalQuality::Missing);
    }
    assert!(begun.elapsed() < Duration::from_secs(5));
    assert!(log.lock().unwrap().is_empty(), "one read is out, not two");
    release.send(()).unwrap();
    drop(release);
    let readings = round_after_return(&mut registry, &log);
    assert_eq!(lost(&readings), [("a_stuck", 0), ("b_quick", 0)]);
    assert_eq!(readings[0].monotonic_ns, 30, "the late reading is not used");
}

#[test]
fn a_topology_change_or_a_stop_reaches_a_sensor_when_its_late_read_returns() {
    let (mut registry, release, log) = stuck_beside_quick();
    registry.sample_all(10);
    assert_eq!(registry.restart_running(), 2);
    drop(release);
    round_after_return(&mut registry, &log);
    assert_eq!(*log.lock().unwrap(), ["read", "stop", "start", "read"]);

    let (mut registry, release, log) = stuck_beside_quick();
    registry.sample_all(10);
    registry.deactivate("a_stuck", 20);
    assert!(matches!(
        registry.activate("a_stuck", 20),
        Err(AdmissionDenied::Unavailable(_))
    ));
    drop(release);
    let begun = Instant::now();
    while log.lock().unwrap().last() != Some(&"stop") {
        assert!(begun.elapsed() < Duration::from_secs(10));
        assert_eq!(lost(&registry.sample_all(30)), [("b_quick", 0)]);
        std::thread::sleep(Duration::from_millis(5));
    }
}
