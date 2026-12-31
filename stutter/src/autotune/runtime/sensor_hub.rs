//! The runtime's sensor registry: cheap, always-on, read-only.
//!
//! The cheap sensors start at once. The PMU sensor is registered but started only when the escalator
//! sees sustained pressure and logs the hypothesis; the registry then admits it under its budget. Readings ride on the observation for status and diagnosis and never
//! trigger a write on their own. Each sensor's cumulative sampling cost is kept so the daemon's
//! incremental overhead stays visible.
use std::{path::Path, time::Instant};

use crate::{
    autotune::sensors::{
        AdmissionDenied, BlockIoSensor, CpuIdleSensor, CpuPowerSensor, DamonSensor, Escalator,
        ExpensiveBudget, NetworkSensor, NumaFaultSensor, NumaMapsSensor, NumaSensor,
        OomGuardSensor, PmuSensor, PmuTargets, PsiSensor, ResctrlMonitorSensor, ResctrlSensor,
        SchedExtSensor, SensorReading, SensorRegistry, Thresholds, session_cgroup_dir,
        user_slice_dir,
    },
    perf_counters::CpuPerfConfig,
};

pub(super) struct SensorHub {
    registry: SensorRegistry,
    cgroup_root: std::path::PathBuf,
    /// The cgroup whose pressure the `psi_cgroup` sensor currently follows.
    tracked_cgroup: Option<String>,
    tracked_process: Option<(u32, u64)>,
    /// The topology the running sensors last measured under.
    topology: Option<String>,
    escalator: Escalator,
    pmu_targets: PmuTargets,
    started: Instant,
    /// Why a sensor could not be admitted, kept for diagnostics instead of failing the runtime.
    unavailable: Vec<(&'static str, String)>,
}

/// Sensors a safety guard reads: never dropped for what they cost.
const GUARDS: &[&str] = &[
    "oom_guard",
    "psi_system",
    "psi_cgroup",
    "sched_ext",
    "cpu_power",
];

impl SensorHub {
    pub(super) fn new(proc_root: &Path) -> Self {
        Self::with_cgroup_root(proc_root, Path::new("/sys/fs/cgroup"))
    }

    pub(super) fn with_cgroup_root(proc_root: &Path, cgroup_root: &Path) -> Self {
        let mut registry = SensorRegistry::new(ExpensiveBudget::default());
        // The PMU sensor is registered but never activated here: only an escalation starts it.
        let pmu = PmuSensor::new(CpuPerfConfig {
            collect_branches: false,
            include_kernel: false,
            max_tasks: 8,
            collect_cache_refs: true,
        });
        let pmu_targets = pmu.targets_handle();
        registry.register(Box::new(pmu));
        registry.register(Box::new(PsiSensor::system(proc_root)));
        registry.register(Box::new(CpuPowerSensor::new(
            Path::new("/sys/devices/system"),
            Path::new("/sys/class"),
        )));
        let started = Instant::now();
        let mut unavailable = Vec::new();
        registry.register(Box::new(NumaSensor::new(Path::new("/sys/devices/system"))));
        registry.register(Box::new(DamonSensor::new(Path::new("/sys/kernel/mm"))));
        registry.register(Box::new(ResctrlSensor::new(Path::new("/sys/fs"))));
        registry.register(Box::new(ResctrlMonitorSensor::new(Path::new("/sys/fs"))));
        registry.register(Box::new(NetworkSensor::new(proc_root.to_path_buf())));
        registry.register(Box::new(NumaFaultSensor::new(proc_root.to_path_buf())));
        registry.register(Box::new(CpuIdleSensor::new(
            Path::new("/sys/devices/system"),
            Path::new("/sys/class"),
        )));
        registry.register(Box::new(SchedExtSensor::new(std::path::PathBuf::from(
            "/sys",
        ))));
        registry.register(Box::new(BlockIoSensor::new(
            proc_root.to_path_buf(),
            std::path::PathBuf::from("/sys"),
        )));
        let mut ids = vec![
            "psi_system",
            "cpu_power",
            "numa_stat",
            "damon_state",
            "resctrl_inventory",
            "resctrl_monitor",
            "network",
            "numa_faults",
            "cpu_idle",
            "sched_ext",
            "block_io",
        ];
        let session = std::fs::read_to_string(proc_root.join("self/cgroup"))
            .ok()
            .and_then(|text| session_cgroup_dir(cgroup_root, &text, crate::syscall::geteuid()))
            .or_else(|| user_slice_dir(cgroup_root, crate::syscall::geteuid()));
        let oom_guard = match session {
            Some(dir) => OomGuardSensor::new(dir),
            None => OomGuardSensor::unavailable(
                "the session cgroup could not be established from /proc/self/cgroup",
            ),
        };
        registry.register(Box::new(oom_guard));
        ids.push("oom_guard");
        // Counter and inventory sensors are read every few seconds, not every tick: an idle
        // controller must stay far below its CPU budget. The guards (memory, thermal, scheduler
        // change) and pressure stay at the tick cadence.
        const SECOND: u64 = 1_000_000_000;
        for (id, seconds) in [
            ("numa_stat", 30),
            ("damon_state", 30),
            ("resctrl_inventory", 30),
            ("resctrl_monitor", 5),
            ("network", 5),
            ("numa_faults", 5),
            ("cpu_idle", 10),
            ("block_io", 5),
            ("cpu_power", 2),
        ] {
            registry.set_min_interval(id, seconds * SECOND);
        }
        for id in ids {
            if let Err(denied) = registry.activate(id, 0) {
                log::info!("sensor {id} unavailable: {}", describe(&denied));
                unavailable.push((id, describe(&denied)));
            }
        }
        registry.admit_by_cost(GUARDS);
        Self {
            registry,
            cgroup_root: cgroup_root.to_path_buf(),
            tracked_cgroup: None,
            tracked_process: None,
            topology: None,
            escalator: Escalator::new(Thresholds::default()),
            pmu_targets,
            started,
            unavailable,
        }
    }

    /// Follows the pressure of the target's own cgroup (for example `/user.slice/app-game.scope`).
    /// A change of target replaces the sensor, so pressure of an old target never describes a new
    /// one; a target without a cgroup, or one whose pressure files are absent, simply has none.
    pub(super) fn track_target_cgroup(&mut self, cgroup_path: Option<&str>) {
        if self.tracked_cgroup.as_deref() == cgroup_path {
            return;
        }
        let now_ns = self.started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        self.registry.deactivate("psi_cgroup", now_ns);
        self.tracked_cgroup = cgroup_path.map(str::to_owned);
        let Some(path) = cgroup_path else { return };
        let relative = path.trim_start_matches('/');
        // The path comes from procfs; never let it climb out of the cgroup mount.
        if relative.split('/').any(|part| part == ".." || part == ".") {
            return;
        }
        self.registry.register(Box::new(PsiSensor::cgroup(
            &self.cgroup_root.join(relative),
        )));
        self.registry.admit_by_cost(GUARDS);
        if let Err(denied) = self.registry.activate("psi_cgroup", now_ns) {
            log::debug!(
                "sensor psi_cgroup unavailable for {path}: {}",
                describe(&denied)
            );
        }
    }

    /// Follows the target process's NUMA page placement. A change of target (pid or start time)
    /// replaces the sensor, so one process's pages never describe another; no target means none.
    pub(super) fn track_target_process(&mut self, target: Option<(u32, u64)>) {
        if self.tracked_process == target {
            return;
        }
        let now_ns = self.started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        self.registry.deactivate("numa_maps", now_ns);
        self.tracked_process = target;
        let Some((pid, start_ticks)) = target else {
            return;
        };
        self.registry.register(Box::new(NumaMapsSensor::new(
            std::path::PathBuf::from("/proc"),
            pid,
            start_ticks,
        )));
        self.registry.admit_by_cost(GUARDS);
        if let Err(denied) = self.registry.activate("numa_maps", now_ns) {
            log::debug!(
                "sensor numa_maps unavailable for pid {pid}: {}",
                describe(&denied)
            );
        }
    }

    /// The threads the PMU sensor would count if an escalation started it.
    /// A sensor of cumulative counters must not difference across a change of CPUs, devices, power source or
    /// knobs: the first sample under a new topology starts the deltas afresh. The first topology seen is no change.
    pub(super) fn note_topology(&mut self, signature: Option<&str>) {
        let Some(signature) = signature else { return };
        if self
            .topology
            .as_deref()
            .is_some_and(|known| known != signature)
        {
            let restarted = self.registry.restart_running();
            log::info!("sensor_topology_changed restarted={restarted}");
        }
        if self.topology.as_deref() != Some(signature) {
            self.topology = Some(signature.to_owned());
        }
    }

    pub(super) fn set_pmu_targets(&self, active: &crate::process_tree::TaskMap) {
        if let Ok(mut targets) = self.pmu_targets.lock() {
            *targets = Some((active.clone(), crate::metrics::TaskStatsMap::default()));
        }
    }

    pub(super) fn probes_over_budget(&self) -> Vec<String> {
        self.registry
            .over_budget()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Samples every running sensor now, then lets sustained pressure start a diagnostic sensor.
    pub(super) fn sample(&mut self) -> Vec<SensorReading> {
        let now_ns = self.started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
        let mut readings = self.registry.sample_all(now_ns);
        for id in self.registry.over_budget() {
            if !self.unavailable.iter().any(|(known, _)| *known == id) {
                log::warn!("sensor {id} rejected: over its admitted sampling cost");
                self.unavailable
                    .push((id, "over its admitted sampling cost".to_owned()));
            }
        }
        if !readings.iter().any(|reading| reading.sensor == "oom_guard")
            && let Some((_, reason)) = self.unavailable.iter().find(|(id, _)| *id == "oom_guard")
        {
            readings.push(SensorReading {
                sensor: "oom_guard".to_owned(),
                monotonic_ns: now_ns,
                scope: crate::autotune::sensors::SensorScope::Cgroup,
                quality: crate::autotune::objective::ObjectiveSignalQuality::Missing,
                values: Default::default(),
                lost: 1,
                provenance: reason.clone(),
            });
        }
        if let Some(trigger) = self.escalator.observe(&readings, now_ns) {
            log::info!(
                "sensor escalation: {:?} ({})",
                trigger.hypothesis,
                trigger.reason
            );
            match trigger.diagnostic_sensor {
                Some(id) => match self.registry.activate(id, now_ns) {
                    Ok(()) => log::info!("sensor {id} admitted for {:?}", trigger.hypothesis),
                    Err(denied) => log::info!("sensor {id} not admitted: {}", describe(&denied)),
                },
                None => log::info!("no diagnostic sensor exists for {:?}", trigger.hypothesis),
            }
        }
        readings
    }

    #[cfg(test)]
    pub(super) fn unavailable(&self) -> &[(&'static str, String)] {
        &self.unavailable
    }
}

fn describe(denied: &AdmissionDenied) -> String {
    match denied {
        AdmissionDenied::Unavailable(reason) | AdmissionDenied::StartFailed(reason) => {
            reason.clone()
        }
        other => format!("{other:?}"),
    }
}

impl std::fmt::Debug for SensorHub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SensorHub")
            .field("unavailable", &self.unavailable)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autotune::sensors::{
        Availability, Sensor, SensorCost, SensorDescriptor, SensorHealth, SensorScope,
    };

    /// A sensor that spends three milliseconds of CPU on every sample.
    struct Costly;

    impl Sensor for Costly {
        fn descriptor(&self) -> SensorDescriptor {
            SensorDescriptor {
                id: "costly",
                cost: SensorCost::Cheap,
                scope: SensorScope::System,
                requires: "nothing",
            }
        }
        fn probe(&self) -> Availability {
            Availability::Available
        }
        fn start(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
            let spent =
                || crate::syscall::clock_gettime_ns(libc::CLOCK_THREAD_CPUTIME_ID).unwrap_or(0);
            let begun = spent();
            while spent() - begun < 3_000_000 {}
            SensorReading {
                sensor: "costly".to_owned(),
                monotonic_ns,
                scope: SensorScope::System,
                quality: crate::autotune::objective::ObjectiveSignalQuality::Direct,
                values: Default::default(),
                lost: 0,
                provenance: "fake".to_owned(),
            }
        }
        fn health(&self) -> SensorHealth {
            SensorHealth::Healthy
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn a_probe_stopped_for_its_cost_is_named() {
        let root = tempfile::tempdir().unwrap();
        let mut hub = SensorHub::with_cgroup_root(root.path(), root.path());
        hub.registry.register(Box::new(Costly));
        hub.registry.admit_by_cost(GUARDS);
        hub.registry.activate("costly", 0).unwrap();
        assert!(hub.probes_over_budget().is_empty());
        for second in 0..=30 {
            hub.registry.sample_all(second * 1_000_000_000);
        }
        assert_eq!(hub.probes_over_budget(), ["costly"]);
    }

    #[test]
    fn session_oom_guard_uses_the_supplied_cgroup_root_and_emits_complete_deltas() {
        let proc_root = tempfile::tempdir().unwrap();
        let cgroup_root = tempfile::tempdir().unwrap();
        let self_dir = proc_root.path().join("self");
        std::fs::create_dir(&self_dir).unwrap();
        std::fs::write(
            self_dir.join("cgroup"),
            format!(
                "0::/user.slice/user-{}.slice/session.scope\n",
                crate::syscall::geteuid()
            ),
        )
        .unwrap();
        let session = cgroup_root
            .path()
            .join("user.slice")
            .join(format!("user-{}.slice", crate::syscall::geteuid()));
        std::fs::create_dir_all(&session).unwrap();
        std::fs::write(
            session.join("memory.events"),
            "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n",
        )
        .unwrap();
        let mut hub = SensorHub::with_cgroup_root(proc_root.path(), cgroup_root.path());
        let readings = hub.sample();
        let oom = readings
            .iter()
            .find(|reading| reading.sensor == "oom_guard")
            .unwrap();
        assert_eq!(
            oom.quality,
            crate::autotune::objective::ObjectiveSignalQuality::Direct
        );
        assert_eq!(oom.values.len(), 6);
    }

    #[test]
    fn unreadable_session_cgroup_is_emitted_as_an_unavailable_guard() {
        let proc_root = tempfile::tempdir().unwrap();
        let cgroup_root = tempfile::tempdir().unwrap();
        let mut hub = SensorHub::with_cgroup_root(proc_root.path(), cgroup_root.path());
        let readings = hub.sample();
        let oom = readings
            .iter()
            .find(|reading| reading.sensor == "oom_guard")
            .unwrap();
        assert_eq!(
            oom.quality,
            crate::autotune::objective::ObjectiveSignalQuality::Missing
        );
        assert!(oom.lost > 0);
        assert!(crate::autotune::sensors::memory_guard_event(&readings).is_some());
    }

    struct Counted(std::sync::Arc<std::sync::atomic::AtomicUsize>);

    impl crate::autotune::sensors::Sensor for Counted {
        fn descriptor(&self) -> crate::autotune::sensors::SensorDescriptor {
            crate::autotune::sensors::SensorDescriptor {
                id: "counted",
                cost: crate::autotune::sensors::SensorCost::Cheap,
                scope: crate::autotune::sensors::SensorScope::System,
                requires: "nothing",
            }
        }
        fn probe(&self) -> crate::autotune::sensors::Availability {
            crate::autotune::sensors::Availability::Available
        }
        fn start(&mut self) -> Result<(), String> {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
            SensorReading {
                sensor: "counted".into(),
                monotonic_ns,
                scope: crate::autotune::sensors::SensorScope::System,
                quality: crate::autotune::objective::ObjectiveSignalQuality::Direct,
                values: Default::default(),
                lost: 0,
                provenance: "fake".into(),
            }
        }
        fn health(&self) -> crate::autotune::sensors::SensorHealth {
            crate::autotune::sensors::SensorHealth::Healthy
        }
        fn stop(&mut self) {}
    }

    #[test]
    fn only_a_changed_topology_signature_restarts_the_hubs_sensors() {
        let root = tempfile::tempdir().unwrap();
        let mut hub = SensorHub::with_cgroup_root(root.path(), root.path());
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        hub.registry.register(Box::new(Counted(starts.clone())));
        hub.registry.activate("counted", 0).unwrap();
        let mut after = |signature| {
            hub.note_topology(signature);
            starts.load(std::sync::atomic::Ordering::SeqCst)
        };
        assert_eq!(after(Some("a")), 1, "the first signature is no change");
        assert_eq!(after(Some("a")), 1);
        assert_eq!(after(None), 1, "an unread signature is not a change");
        assert_eq!(after(Some("b")), 2);
        assert_eq!(after(Some("b")), 2);
        assert_eq!(after(Some("a")), 3, "changing back is a change");
    }
}
