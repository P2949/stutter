//! Admission of sensors: cheap ones always, expensive ones one at a time with a cap.
use std::{
    collections::BTreeMap,
    sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError},
    time::{Duration, Instant},
};

use super::{
    Availability, Sensor, SensorCost, SensorDescriptor, SensorReading,
    budget::{CHEAP_ADMITTED_NS_PER_S, CostAccount, CostVerdict, EXPENSIVE_ADMITTED_NS_PER_S},
};
use crate::autotune::objective::ObjectiveSignalQuality;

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
    Cooling {
        remaining_ns: u64,
    },
    StartFailed(String),
    /// Its sampling cost more than it was admitted with, earlier in this session.
    OverBudget,
}

/// The longest one round of sampling may hold the caller, however many sensors do not answer.
const SAMPLE_DEADLINE: Duration = Duration::from_millis(500);

/// What a sampling thread hands back: the sensor, what it read, how long the read took and, when it could be read,
/// the CPU time the thread spent on it.
type Sampled = (Box<dyn Sensor>, SensorReading, u64, Option<u64>);

fn thread_cpu_ns() -> Option<u64> {
    crate::syscall::clock_gettime_ns(libc::CLOCK_THREAD_CPUTIME_ID).ok()
}

struct Entry {
    descriptor: SensorDescriptor,
    /// `None` while a sampling thread holds the sensor.
    sensor: Option<Box<dyn Sensor>>,
    /// Where a read that missed its deadline will return the sensor.
    out: Option<Receiver<Sampled>>,
    /// The topology changed while the sensor was out: restart it when it returns.
    restart_on_return: bool,
    running_since: Option<u64>,
    /// Time spent inside `sample`, as the sensor's own incremental cost.
    cost_ns: u64,
    /// Shortest time between two samples of this sensor; `0` samples on every call.
    min_interval_ns: u64,
    last_sample_ns: Option<u64>,
    account: CostAccount,
    rejected: bool,
}

impl Entry {
    fn add_cost(&mut self, cost_ns: u64) {
        self.cost_ns = self.cost_ns.saturating_add(cost_ns);
    }

    /// Takes back a sensor whose late read has finished. The reading is stale and dropped.
    fn collect_late(&mut self) {
        let Some(out) = self.out.as_ref() else { return };
        match out.try_recv() {
            Ok((mut sensor, _, cost_ns, cpu_ns)) => {
                self.out = None;
                self.add_cost(cost_ns);
                self.account.add(cpu_ns);
                let restart = std::mem::take(&mut self.restart_on_return);
                if self.running_since.is_none() {
                    sensor.stop();
                } else if restart {
                    sensor.stop();
                    if sensor.start().is_err() {
                        self.running_since = None;
                    }
                }
                self.sensor = Some(sensor);
            }
            Err(TryRecvError::Empty) => {}
            // The thread died with the sensor.
            Err(TryRecvError::Disconnected) => {
                self.out = None;
                self.running_since = None;
            }
        }
    }

    /// Reads on a thread of its own, so a read stuck in the kernel holds neither the caller nor other sensors.
    fn dispatch(&mut self, now_ns: u64) -> Option<Receiver<Sampled>> {
        let mut sensor = self.sensor.take()?;
        let (sent, out) = std::sync::mpsc::sync_channel(1);
        let spawned = std::thread::Builder::new()
            .name(format!("sensor-{}", self.descriptor.id))
            .spawn(move || {
                let begun = Instant::now();
                let cpu_begun = thread_cpu_ns();
                let reading = sensor.sample(now_ns);
                let cpu_ns = cpu_begun
                    .zip(thread_cpu_ns())
                    .map(|(begun, ended)| ended.saturating_sub(begun));
                let cost_ns = begun.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
                // A receiver gone means the sensor was replaced; it is dropped here.
                let _ = sent.send((sensor, reading, cost_ns, cpu_ns));
            });
        if let Err(error) = spawned {
            log::warn!("sensor {} could not be read: {error}", self.descriptor.id);
        }
        Some(out)
    }

    /// What stands for a sensor that did not answer: nothing read, and marked lost so no guard takes it as clean.
    fn unanswered(&self, now_ns: u64) -> SensorReading {
        SensorReading {
            sensor: self.descriptor.id.to_owned(),
            monotonic_ns: now_ns,
            scope: self.descriptor.scope,
            quality: ObjectiveSignalQuality::Missing,
            values: Default::default(),
            lost: 1,
            provenance: "the read did not return within the sample deadline".to_owned(),
        }
    }
}

pub struct SensorRegistry {
    budget: ExpensiveBudget,
    entries: BTreeMap<&'static str, Entry>,
    last_expensive_stop_ns: Option<u64>,
    deadline: Duration,
}

impl Default for SensorRegistry {
    fn default() -> Self {
        Self::new(ExpensiveBudget::default())
    }
}

impl SensorRegistry {
    pub fn new(budget: ExpensiveBudget) -> Self {
        Self {
            budget,
            entries: BTreeMap::new(),
            last_expensive_stop_ns: None,
            deadline: SAMPLE_DEADLINE,
        }
    }

    pub fn register(&mut self, sensor: Box<dyn Sensor>) {
        let descriptor = sensor.descriptor();
        // What a sensor has cost, and its rejection, outlast a change of what it watches.
        let (account, rejected) = self
            .entries
            .get(descriptor.id)
            .map_or_else(Default::default, |entry| (entry.account, entry.rejected));
        self.entries.insert(
            descriptor.id,
            Entry {
                descriptor,
                sensor: Some(sensor),
                out: None,
                restart_on_return: false,
                running_since: None,
                cost_ns: 0,
                min_interval_ns: 0,
                last_sample_ns: None,
                account,
                rejected,
            },
        );
    }

    /// Admits every sensor registered so far with the figure of its cost class, except the `guards`, which are never
    /// dropped for what they cost.
    pub fn admit_by_cost(&mut self, guards: &[&str]) {
        for (id, entry) in &mut self.entries {
            entry.account.admitted_ns_per_s = (!guards.contains(id)).then(|| {
                if Self::expensive(entry.descriptor.cost) {
                    EXPENSIVE_ADMITTED_NS_PER_S
                } else {
                    CHEAP_ADMITTED_NS_PER_S
                }
            });
        }
    }

    pub fn cost_verdict(&self, id: &str) -> Option<CostVerdict> {
        self.entries.get(id).map(|entry| entry.account.verdict())
    }

    /// The sensors stopped for costing more than they were admitted with.
    pub fn over_budget(&self) -> Vec<&'static str> {
        self.entries
            .iter()
            .filter(|(_, entry)| entry.rejected)
            .map(|(id, _)| *id)
            .collect()
    }

    fn reject_over_budget(&mut self, now_ns: u64) {
        for entry in self.entries.values_mut() {
            if entry.running_since.is_none() || entry.account.verdict() != CostVerdict::Exceeded {
                continue;
            }
            // One still out is stopped when it returns.
            if let Some(sensor) = entry.sensor.as_mut() {
                sensor.stop();
            }
            entry.running_since = None;
            entry.rejected = true;
            entry.account.pause();
            if Self::expensive(entry.descriptor.cost) {
                self.last_expensive_stop_ns = Some(now_ns);
            }
        }
    }

    fn expensive(cost: SensorCost) -> bool {
        matches!(cost, SensorCost::Moderate | SensorCost::Escalation)
    }

    fn running_expensive(&self) -> usize {
        self.entries
            .values()
            .filter(|entry| entry.running_since.is_some() && Self::expensive(entry.descriptor.cost))
            .count()
    }

    /// Starts sensor `id` at `now_ns` if its probe passes and the budget allows. A failure here
    /// affects only the candidates that depend on this sensor.
    pub fn activate(&mut self, id: &str, now_ns: u64) -> Result<(), AdmissionDenied> {
        let cost = self
            .entries
            .get(id)
            .ok_or(AdmissionDenied::Unknown)?
            .descriptor
            .cost;
        if cost == SensorCost::Offline {
            return Err(AdmissionDenied::Offline);
        }
        if self.entries.get(id).is_some_and(|entry| entry.rejected) {
            return Err(AdmissionDenied::OverBudget);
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
        entry.collect_late();
        let Some(sensor) = entry.sensor.as_mut() else {
            return Err(AdmissionDenied::Unavailable(
                "an earlier read has not returned".to_owned(),
            ));
        };
        if let Availability::Unavailable(reason) = sensor.probe() {
            return Err(AdmissionDenied::Unavailable(reason));
        }
        sensor.start().map_err(AdmissionDenied::StartFailed)?;
        entry.running_since = Some(now_ns);
        // However it last stopped, the time since is not its own.
        entry.account.pause();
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
            let Some(sensor) = entry.sensor.as_mut() else {
                entry.restart_on_return = true;
                restarted += 1;
                continue;
            };
            sensor.stop();
            if sensor.start().is_ok() {
                restarted += 1;
            } else {
                entry.running_since = None;
            }
        }
        restarted
    }

    /// Samples every running sensor, stopping any expensive one past its duration cap. All reads of a round share
    /// one deadline; a sensor that misses it is reported lost on every round until its read returns.
    pub fn sample_all(&mut self, now_ns: u64) -> Vec<SensorReading> {
        let max = self.budget.max_duration_ns;
        let mut round = Vec::new();
        let mut stopped_expensive = false;
        for (id, entry) in &mut self.entries {
            entry.collect_late();
            let Some(since) = entry.running_since else {
                continue;
            };
            let expensive = Self::expensive(entry.descriptor.cost);
            if expensive && now_ns.saturating_sub(since) > max {
                if let Some(sensor) = entry.sensor.as_mut() {
                    sensor.stop();
                }
                entry.running_since = None;
                entry.account.pause();
                stopped_expensive = true;
                continue;
            }
            entry.account.round(now_ns);
            if entry.out.is_some() {
                round.push((*id, None));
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
            round.push((*id, entry.dispatch(now_ns)));
        }
        if stopped_expensive {
            self.last_expensive_stop_ns = Some(now_ns);
        }
        let deadline = Instant::now() + self.deadline;
        let mut readings = Vec::new();
        for (id, out) in round {
            let Some(entry) = self.entries.get_mut(id) else {
                continue;
            };
            let Some(out) = out else {
                readings.push(entry.unanswered(now_ns));
                continue;
            };
            match out.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok((sensor, reading, cost_ns, cpu_ns)) => {
                    entry.sensor = Some(sensor);
                    entry.add_cost(cost_ns);
                    entry.account.add(cpu_ns);
                    readings.push(reading);
                }
                Err(RecvTimeoutError::Timeout) => {
                    entry.out = Some(out);
                    readings.push(entry.unanswered(now_ns));
                }
                Err(RecvTimeoutError::Disconnected) => {
                    entry.running_since = None;
                    readings.push(entry.unanswered(now_ns));
                }
            }
        }
        self.reject_over_budget(now_ns);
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
            entry.account.pause();
            // One still out is stopped when it returns.
            if let Some(sensor) = entry.sensor.as_mut() {
                sensor.stop();
            }
            if Self::expensive(entry.descriptor.cost) {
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
        failing.entries.get_mut("remembering").unwrap().sensor = Some(Box::new(Remembering {
            log: Arc::new(Mutex::new(Vec::new())),
            start_ok: false,
        }));
        assert_eq!(failing.restart_running(), 0);
        assert!(
            failing.sample_all(10).is_empty(),
            "a sensor that cannot restart is not kept"
        );
    }
}

#[cfg(test)]
#[path = "registry_deadline_tests.rs"]
mod deadline_tests;
