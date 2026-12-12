//! CPU power context from sysfs: driver, governor, energy preference, requested versus actual
//! frequency, boost, thermal-throttle events and AC state.
//!
//! This is context for diagnosis, never an outcome and never a trigger for a write. Missing files
//! are missing readings, not zeros: a host without RAPL or a throttle counter reports less, and
//! no joules or throttling are invented.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use super::{
    Availability, Sensor, SensorCost, SensorDescriptor, SensorHealth, SensorReading, SensorScope,
};
use crate::autotune::objective::ObjectiveSignalQuality;

fn read_text(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_text(path)?.parse().ok()
}

pub struct CpuPowerSensor {
    /// `/sys/devices/system`.
    system_root: PathBuf,
    /// `/sys/class`.
    class_root: PathBuf,
    previous_throttle: Option<ThrottleSet>,
    health: SensorHealth,
}

/// One reading of the throttle counters and the exact set of counters it summed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ThrottleSet {
    identity: Vec<String>,
    total: u64,
}

impl CpuPowerSensor {
    pub fn new(system_root: &Path, class_root: &Path) -> Self {
        Self {
            system_root: system_root.to_path_buf(),
            class_root: class_root.to_path_buf(),
            previous_throttle: None,
            health: SensorHealth::Healthy,
        }
    }

    fn policies(&self) -> Vec<(u32, PathBuf)> {
        let Ok(entries) = fs::read_dir(self.system_root.join("cpu/cpufreq")) else {
            return Vec::new();
        };
        let mut policies: Vec<(u32, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let number = entry
                    .file_name()
                    .to_str()?
                    .strip_prefix("policy")?
                    .parse::<u32>()
                    .ok()?;
                Some((number, entry.path()))
            })
            .collect();
        policies.sort();
        policies
    }

    /// The throttle counters of every CPU that exposes them, each counted once for the scope it measures: a package
    /// counter is shared by every CPU of its package and a core counter by every thread of its core, so summing per
    /// CPU would count one counter many times. `None` when nothing is readable or any counter that exists cannot be
    /// read (a partial set is not comparable with another reading).
    fn throttle_set(&self) -> Option<ThrottleSet> {
        let entries = fs::read_dir(self.system_root.join("cpu")).ok()?;
        let mut counters: BTreeMap<String, u64> = BTreeMap::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("cpu") || !name[3..].bytes().all(|byte| byte.is_ascii_digit()) {
                continue;
            }
            let cpu = entry.path();
            let topology = |file: &str| read_text(&cpu.join("topology").join(file));
            let package = topology("physical_package_id");
            let core = topology("core_id");
            for (file, scope) in [
                ("core_throttle_count", "core"),
                ("package_throttle_count", "package"),
            ] {
                let path = cpu.join("thermal_throttle").join(file);
                if !path.exists() {
                    continue;
                }
                let count = read_u64(&path)?;
                let key = match (scope, &package, &core) {
                    ("package", Some(package), _) => format!("package{package}"),
                    ("core", Some(package), Some(core)) => format!("package{package}/core{core}"),
                    _ => format!("{name}/{scope}"),
                };
                // Threads of one core report one value; a disagreement is not one counter.
                if counters
                    .insert(key, count)
                    .is_some_and(|seen| seen != count)
                {
                    return None;
                }
            }
        }
        let mut total: u64 = 0;
        for count in counters.values() {
            total = total.checked_add(*count)?;
        }
        (!counters.is_empty()).then(|| ThrottleSet {
            identity: counters.keys().cloned().collect(),
            total,
        })
    }

    fn on_ac(&self) -> Option<bool> {
        let entries = fs::read_dir(self.class_root.join("power_supply")).ok()?;
        let mut any_mains = false;
        for entry in entries.flatten() {
            if read_text(&entry.path().join("type")).as_deref() == Some("Mains") {
                any_mains = true;
                if read_u64(&entry.path().join("online")) == Some(1) {
                    return Some(true);
                }
            }
        }
        any_mains.then_some(false)
    }
}

impl Sensor for CpuPowerSensor {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: "cpu_power",
            cost: SensorCost::Cheap,
            scope: SensorScope::System,
            requires: "cpufreq sysfs (a cpufreq driver)",
        }
    }

    fn probe(&self) -> Availability {
        if self.policies().is_empty() {
            Availability::Unavailable(format!(
                "no cpufreq policy under {}",
                self.system_root.join("cpu/cpufreq").display()
            ))
        } else {
            Availability::Available
        }
    }

    fn start(&mut self) -> Result<(), String> {
        match self.probe() {
            Availability::Available => {
                self.previous_throttle = None;
                Ok(())
            }
            Availability::Unavailable(reason) => {
                self.health = SensorHealth::Failed(reason.clone());
                Err(reason)
            }
        }
    }

    fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
        let mut values = BTreeMap::new();
        let mut combos: BTreeMap<String, u32> = BTreeMap::new();
        let mut lost = 0;
        let mut degraded = None;
        for (number, dir) in self.policies() {
            let (cur, max, min) = (
                read_u64(&dir.join("scaling_cur_freq")),
                read_u64(&dir.join("scaling_max_freq")),
                read_u64(&dir.join("scaling_min_freq")),
            );
            for (name, value) in [("cur_khz", cur), ("max_khz", max), ("min_khz", min)] {
                if let Some(value) = value {
                    values.insert(format!("policy{number}_{name}"), value as f64);
                }
            }
            if let (Some(cur), Some(max)) = (cur, max)
                && max > 0
            {
                values.insert(
                    format!("policy{number}_cur_over_max"),
                    cur as f64 / max as f64,
                );
            }
            let describe =
                |file: &str| read_text(&dir.join(file)).unwrap_or_else(|| "unknown".to_owned());
            *combos
                .entry(format!(
                    "{}/{}/{}",
                    describe("scaling_driver"),
                    describe("scaling_governor"),
                    describe("energy_performance_preference")
                ))
                .or_default() += 1;
        }
        if let Some(no_turbo) = read_u64(&self.system_root.join("cpu/intel_pstate/no_turbo")) {
            values.insert(
                "boost_enabled".to_owned(),
                if no_turbo == 0 { 1.0 } else { 0.0 },
            );
        } else if let Some(boost) = read_u64(&self.system_root.join("cpu/cpufreq/boost")) {
            values.insert("boost_enabled".to_owned(), boost as f64);
        }
        if let Some(on_ac) = self.on_ac() {
            values.insert("on_ac".to_owned(), if on_ac { 1.0 } else { 0.0 });
        }
        // A delta needs two readings of the very same counter set with no step back; a changed set, a reset or an
        // unreadable read rebaselines, so a gap is never bridged into a favourable or spurious delta.
        match (self.throttle_set(), self.previous_throttle.take()) {
            (Some(now), Some(before))
                if now.identity == before.identity && now.total >= before.total =>
            {
                values.insert(
                    "throttle_events_delta".to_owned(),
                    (now.total - before.total) as f64,
                );
                self.previous_throttle = Some(now);
            }
            (Some(now), Some(before)) => {
                lost += 1;
                degraded = Some(if now.identity == before.identity {
                    "a throttle counter went backwards".to_owned()
                } else {
                    "the set of throttle counters changed".to_owned()
                });
                self.previous_throttle = Some(now);
            }
            (Some(now), None) => self.previous_throttle = Some(now),
            (None, Some(_)) => {
                lost += 1;
                degraded = Some("the throttle counters could not be read completely".to_owned());
            }
            (None, None) => {}
        }
        self.health = degraded.map_or(SensorHealth::Healthy, SensorHealth::Degraded);
        let provenance = combos
            .iter()
            .map(|(combo, count)| format!("{combo} x{count}"))
            .collect::<Vec<_>>()
            .join("; ");
        SensorReading {
            sensor: "cpu_power".to_owned(),
            monotonic_ns,
            scope: SensorScope::System,
            quality: if values.is_empty() {
                ObjectiveSignalQuality::Missing
            } else {
                ObjectiveSignalQuality::Direct
            },
            values,
            lost,
            provenance: format!("driver/governor/epp: {provenance}"),
        }
    }

    fn health(&self) -> SensorHealth {
        self.health.clone()
    }

    fn stop(&mut self) {
        self.previous_throttle = None;
    }
}

/// Whether the CPU throttled for thermal reasons in `readings`' interval. A comparison that ran
/// through throttling measured the heat, not the candidate, so the runtime invalidates it.
pub fn thermal_guard_event(readings: &[SensorReading]) -> Option<String> {
    let reading = readings
        .iter()
        .find(|reading| reading.sensor == "cpu_power")?;
    let events = reading
        .values
        .get("throttle_events_delta")
        .copied()
        .filter(|events| *events > 0.0)?;
    Some(format!(
        "{events} thermal throttle event(s) in the interval"
    ))
}
