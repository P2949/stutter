//! Admission of sensors: cheap ones always, expensive ones one at a time with a cap.
use std::collections::BTreeMap;

use super::{Availability, Sensor, SensorCost, SensorReading};

/// Limits on expensive sensors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExpensiveBudget {
    /// How many Moderate/Escalation sensors may run at once.
    pub max_concurrent: usize,
    /// How long one may run before it must be stopped.
    pub max_duration_ns: u64,
    /// How long after one stops before another may start.
    pub cooling_ns: u64,
}

impl Default for ExpensiveBudget {
    fn default() -> Self {
        Self {
            max_concurrent: 1,
            max_duration_ns: 30_000_000_000,
            cooling_ns: 60_000_000_000,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionDenied {
    Unknown,
    Offline,
    Unavailable(String),
    ConcurrencyLimit,
    Cooling { remaining_ns: u64 },
    StartFailed(String),
}

struct Entry {
    sensor: Box<dyn Sensor>,
    running_since: Option<u64>,
    /// Time spent inside `sample`, as the sensor's own incremental cost.
    cost_ns: u64,
    /// Shortest time between two samples of this sensor; `0` samples on every call.
    min_interval_ns: u64,
    last_sample_ns: Option<u64>,
}

#[derive(Default)]
pub struct SensorRegistry {
    budget: ExpensiveBudget,
    entries: BTreeMap<&'static str, Entry>,
    last_expensive_stop_ns: Option<u64>,
}

impl SensorRegistry {
    pub fn new(budget: ExpensiveBudget) -> Self {
        Self {
            budget,
            ..Self::default()
        }
    }

    pub fn register(&mut self, sensor: Box<dyn Sensor>) {
        self.entries.insert(
            sensor.descriptor().id,
            Entry {
                sensor,
                running_since: None,
                cost_ns: 0,
                min_interval_ns: 0,
                last_sample_ns: None,
            },
        );
    }

    fn expensive(cost: SensorCost) -> bool {
        matches!(cost, SensorCost::Moderate | SensorCost::Escalation)
    }

    fn running_expensive(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| {
                entry.running_since.is_some() && Self::expensive(entry.sensor.descriptor().cost)
            })
            .count()
    }

    /// Starts sensor `id` at `now_ns` if its probe passes and the budget allows. A failure here
    /// affects only the candidates that depend on this sensor.
    pub fn activate(&mut self, id: &str, now_ns: u64) -> Result<(), AdmissionDenied> {
        let cost = self
            .entries
            .get(id)
            .ok_or(AdmissionDenied::Unknown)?
            .sensor
            .descriptor()
            .cost;
        if cost == SensorCost::Offline {
            return Err(AdmissionDenied::Offline);
        }
        if Self::expensive(cost) {
            if self.running_expensive() >= self.budget.max_concurrent {
                return Err(AdmissionDenied::ConcurrencyLimit);
            }
            if let Some(stopped) = self.last_expensive_stop_ns {
                let ready = stopped.saturating_add(self.budget.cooling_ns);
                if now_ns < ready {
                    return Err(AdmissionDenied::Cooling {
                        remaining_ns: ready - now_ns,
                    });
                }
            }
        }
        let entry = self.entries.get_mut(id).ok_or(AdmissionDenied::Unknown)?;
        if let Availability::Unavailable(reason) = entry.sensor.probe() {
            return Err(AdmissionDenied::Unavailable(reason));
        }
        entry.sensor.start().map_err(AdmissionDenied::StartFailed)?;
        entry.running_since = Some(now_ns);
        Ok(())
    }

    /// Restarts every running sensor so a delta never spans a change of topology: each one drops what it
    /// remembered from before. The start time stays, so repeated restarts never extend an expensive
    /// sensor past its duration cap; one that cannot start again is stopped instead of kept.
    pub fn restart_running(&mut self) -> usize {
        let mut restarted = 0;
        for entry in self.entries.values_mut() {
            if entry.running_since.is_none() {
                continue;
            }
            entry.sensor.stop();
            if entry.sensor.start().is_ok() {
                restarted += 1;
            } else {
                entry.running_since = None;
            }
        }
        restarted
    }

    /// Samples every running sensor, stopping any expensive one past its duration cap.
    pub fn sample_all(&mut self, now_ns: u64) -> Vec<SensorReading> {
        let max = self.budget.max_duration_ns;
        let mut readings = Vec::new();
        let mut stopped_expensive = false;
        for entry in self.entries.values_mut() {
            let Some(since) = entry.running_since else {
                continue;
            };
            let expensive = Self::expensive(entry.sensor.descriptor().cost);
            if expensive && now_ns.saturating_sub(since) > max {
                entry.sensor.stop();
                entry.running_since = None;
                stopped_expensive = true;
                continue;
            }
            if entry.min_interval_ns > 0
                && entry
                    .last_sample_ns
                    .is_some_and(|last| now_ns.saturating_sub(last) < entry.min_interval_ns)
            {
                continue;
            }
            entry.last_sample_ns = Some(now_ns);
            let begun = std::time::Instant::now();
            readings.push(entry.sensor.sample(now_ns));
            entry.cost_ns = entry
                .cost_ns
                .saturating_add(begun.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        }
        if stopped_expensive {
            self.last_expensive_stop_ns = Some(now_ns);
        }
        readings
    }

    /// Samples sensor `id` at most once per `interval_ns` (`0` restores every call). A sensor of
    /// cumulative counters reports a longer window, never a wrong one, when it is sampled less often.
    pub fn set_min_interval(&mut self, id: &str, interval_ns: u64) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.min_interval_ns = interval_ns;
        }
    }

    pub fn deactivate(&mut self, id: &str, now_ns: u64) {
        if let Some(entry) = self.entries.get_mut(id)
            && entry.running_since.take().is_some()
        {
            entry.sensor.stop();
            if Self::expensive(entry.sensor.descriptor().cost) {
                self.last_expensive_stop_ns = Some(now_ns);
            }
        }
    }

    /// Cumulative time each sensor has spent sampling, for overhead accounting.
    pub fn overhead_ns(&self) -> BTreeMap<&'static str, u64> {
        self.entries
            .iter()
            .map(|(id, entry)| (*id, entry.cost_ns))
            .collect()
    }
}

#[cfg(test)]
mod restart_tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::autotune::sensors::{SensorDescriptor, SensorHealth, SensorScope};

    struct Remembering {
        log: Arc<Mutex<Vec<&'static str>>>,
        start_ok: bool,
    }

    impl Sensor for Remembering {
        fn descriptor(&self) -> SensorDescriptor {
            SensorDescriptor {
                id: "remembering",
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
            if self.start_ok {
                Ok(())
            } else {
                Err("gone".into())
            }
        }
        fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
            SensorReading {
                sensor: "remembering".into(),
                monotonic_ns,
                scope: SensorScope::System,
                quality: crate::autotune::objective::ObjectiveSignalQuality::Direct,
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

    #[test]
    fn a_topology_change_restarts_running_sensors_only_and_a_failed_restart_stops_one() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut registry = SensorRegistry::default();
        registry.register(Box::new(Remembering {
            log: log.clone(),
            start_ok: true,
        }));
        // Nothing is running yet: nothing is restarted.
        assert_eq!(registry.restart_running(), 0);
        assert!(log.lock().unwrap().is_empty());
        registry.activate("remembering", 5).unwrap();
        log.lock().unwrap().clear();
        assert_eq!(registry.restart_running(), 1);
        assert_eq!(
            *log.lock().unwrap(),
            ["stop", "start"],
            "state is dropped before it is read again"
        );
        assert_eq!(
            registry.sample_all(10).len(),
            1,
            "a restarted sensor keeps sampling"
        );

        let mut failing = SensorRegistry::default();
        failing.register(Box::new(Remembering {
            log: Arc::new(Mutex::new(Vec::new())),
            start_ok: true,
        }));
        failing.activate("remembering", 5).unwrap();
        failing.entries.get_mut("remembering").unwrap().sensor = Box::new(Remembering {
            log: Arc::new(Mutex::new(Vec::new())),
            start_ok: false,
        });
        assert_eq!(failing.restart_running(), 0);
        assert!(
            failing.sample_all(10).is_empty(),
            "a sensor that cannot restart is not kept"
        );
    }
}
