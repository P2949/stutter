//! Read-only memory-domain sensors: NUMA locality, DAMON state and resctrl inventory.
//!
//! These observe; they never configure DAMOS, move pages or write a schemata. DAMON's admin files
//! are root-only, so an unprivileged read reports `permission denied` as the reason it is
//! unavailable instead of a healthy empty reading. No address or region detail is read at all.
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use super::{
    Availability, Sensor, SensorCost, SensorDescriptor, SensorHealth, SensorReading, SensorScope,
};
use crate::autotune::objective::ObjectiveSignalQuality;

fn read_text(path: &Path) -> Result<String, String> {
    fs::read_to_string(path)
        .map(|text| text.trim().to_owned())
        .map_err(|error| match error.kind() {
            io::ErrorKind::PermissionDenied => format!("{}: permission denied", path.display()),
            io::ErrorKind::NotFound => format!("{} does not exist", path.display()),
            _ => format!("{}: {error}", path.display()),
        })
}

fn reading(
    id: &str,
    scope: SensorScope,
    monotonic_ns: u64,
    values: BTreeMap<String, f64>,
    lost: u64,
    provenance: String,
) -> SensorReading {
    SensorReading {
        sensor: id.to_owned(),
        monotonic_ns,
        scope,
        quality: if values.is_empty() {
            ObjectiveSignalQuality::Missing
        } else {
            ObjectiveSignalQuality::Direct
        },
        values,
        lost,
        provenance,
    }
}

/// NUMA hit, miss and locality counters summed over nodes, as deltas.
pub struct NumaSensor {
    node_root: PathBuf,
    previous: Option<NodeTotals>,
    health: SensorHealth,
}

/// Counters summed over the nodes named here: sums over different nodes cannot be subtracted.
struct NodeTotals {
    nodes: BTreeSet<String>,
    counters: BTreeMap<String, u64>,
}

impl NumaSensor {
    pub fn new(system_root: &Path) -> Self {
        Self {
            node_root: system_root.join("node"),
            previous: None,
            health: SensorHealth::Healthy,
        }
    }

    fn totals(&self) -> Option<NodeTotals> {
        let mut totals = NodeTotals {
            nodes: BTreeSet::new(),
            counters: BTreeMap::new(),
        };
        for entry in fs::read_dir(&self.node_root).ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if !name
                .strip_prefix("node")
                .is_some_and(|id| id.parse::<u32>().is_ok())
            {
                continue;
            }
            // One unreadable node leaves the sum partial, which is not a total.
            let text = fs::read_to_string(entry.path().join("numastat")).ok()?;
            totals.nodes.insert(name);
            for line in text.lines() {
                if let Some((key, value)) = line.split_once(' ')
                    && let Ok(value) = value.trim().parse::<u64>()
                {
                    *totals.counters.entry(key.to_owned()).or_default() += value;
                }
            }
        }
        (!totals.nodes.is_empty()).then_some(totals)
    }
}

impl Sensor for NumaSensor {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: "numa_stat",
            cost: SensorCost::Cheap,
            scope: SensorScope::System,
            requires: "NUMA sysfs numastat (any node)",
        }
    }

    fn probe(&self) -> Availability {
        if self.totals().is_some() {
            Availability::Available
        } else {
            Availability::Unavailable(format!(
                "no node numastat under {}",
                self.node_root.display()
            ))
        }
    }

    fn start(&mut self) -> Result<(), String> {
        match self.probe() {
            Availability::Available => {
                self.previous = None;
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
        let mut lost = 0;
        let mut degraded = None;
        if let Some(now) = self.totals() {
            if let Some(before) = &self.previous
                && before.nodes != now.nodes
            {
                degraded = Some("the set of memory nodes changed".to_owned());
            } else if let Some(before) = &self.previous {
                for key in [
                    "numa_hit",
                    "numa_miss",
                    "numa_foreign",
                    "local_node",
                    "other_node",
                ] {
                    let (after, was) = match (now.counters.get(key), before.counters.get(key)) {
                        (Some(&after), Some(&was)) => (after, was),
                        (None, Some(_)) => {
                            lost += 1;
                            degraded = Some(format!("numastat {key} disappeared"));
                            continue;
                        }
                        _ => continue,
                    };
                    if after >= was {
                        values.insert(format!("{key}_delta"), (after - was) as f64);
                    } else {
                        lost += 1;
                        degraded = Some(format!("numastat {key} went backwards"));
                    }
                }
                let local = values.get("local_node_delta").copied().unwrap_or(0.0);
                let other = values.get("other_node_delta").copied().unwrap_or(0.0);
                // A ratio needs events: no allocations in the interval is no ratio, not zero.
                if local + other > 0.0 {
                    values.insert("remote_ratio".to_owned(), other / (local + other));
                }
            }
            self.previous = Some(now);
        } else {
            degraded = Some("numastat became unreadable".to_owned());
        }
        self.health = degraded.map_or(SensorHealth::Healthy, SensorHealth::Degraded);
        reading(
            "numa_stat",
            SensorScope::System,
            monotonic_ns,
            values,
            lost,
            self.node_root.display().to_string(),
        )
    }

    fn health(&self) -> SensorHealth {
        self.health.clone()
    }

    fn stop(&mut self) {
        self.previous = None;
    }
}

/// How many kdamonds exist and run, and how many schemes are installed by someone. Only counts.
pub struct DamonSensor {
    root: PathBuf,
    health: SensorHealth,
}

impl DamonSensor {
    pub fn new(kernel_mm_root: &Path) -> Self {
        Self {
            root: kernel_mm_root.join("damon/admin/kdamonds"),
            health: SensorHealth::Healthy,
        }
    }

    fn counts(&self) -> Result<(u64, u64, u64), String> {
        let total: u64 = read_text(&self.root.join("nr_kdamonds"))?
            .parse()
            .map_err(|_| "nr_kdamonds is not a number".to_owned())?;
        let (mut running, mut schemes) = (0, 0);
        // A count over only the files that could be read would pass for an idle DAMON.
        let number = |path: PathBuf| -> Result<u64, String> {
            read_text(&path)?
                .parse()
                .map_err(|_| format!("{} is not a number", path.display()))
        };
        for index in 0..total.min(64) {
            let dir = self.root.join(index.to_string());
            if read_text(&dir.join("state"))? == "on" {
                running += 1;
            }
            let contexts = number(dir.join("contexts/nr_contexts"))?;
            for context in 0..contexts.min(16) {
                schemes += number(dir.join(format!("contexts/{context}/schemes/nr_schemes")))?;
            }
        }
        Ok((total, running, schemes))
    }
}

impl Sensor for DamonSensor {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: "damon_state",
            cost: SensorCost::Cheap,
            scope: SensorScope::System,
            requires: "DAMON sysfs admin interface (root-readable on most kernels)",
        }
    }

    fn probe(&self) -> Availability {
        match self.counts() {
            Ok(_) => Availability::Available,
            Err(reason) => Availability::Unavailable(reason),
        }
    }

    fn start(&mut self) -> Result<(), String> {
        match self.probe() {
            Availability::Available => Ok(()),
            Availability::Unavailable(reason) => Err(reason),
        }
    }

    fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
        let mut values = BTreeMap::new();
        match self.counts() {
            Ok((total, running, schemes)) => {
                values.insert("kdamonds".to_owned(), total as f64);
                values.insert("kdamonds_running".to_owned(), running as f64);
                values.insert("schemes_installed".to_owned(), schemes as f64);
                self.health = SensorHealth::Healthy;
            }
            Err(reason) => self.health = SensorHealth::Failed(reason),
        }
        reading(
            "damon_state",
            SensorScope::System,
            monotonic_ns,
            values,
            0,
            self.root.display().to_string(),
        )
    }

    fn health(&self) -> SensorHealth {
        self.health.clone()
    }

    fn stop(&mut self) {}
}

/// resctrl inventory: closids, rmids and groups. Reports unavailable when it is not mounted.
pub struct ResctrlSensor {
    root: PathBuf,
    health: SensorHealth,
}

impl ResctrlSensor {
    pub fn new(fs_root: &Path) -> Self {
        Self {
            root: fs_root.join("resctrl"),
            health: SensorHealth::Healthy,
        }
    }

    fn inventory(&self) -> Result<BTreeMap<String, f64>, String> {
        if !self.root.join("info").is_dir() {
            return Err(format!("{} is not mounted", self.root.display()));
        }
        let mut values = BTreeMap::new();
        for (key, path) in [
            ("l3_closids", "info/L3/num_closids"),
            ("l3_rmids", "info/L3_MON/num_rmids"),
            ("mba_closids", "info/MB/num_closids"),
        ] {
            // Hardware without the feature has no file; a file that cannot be read is not that.
            let path = self.root.join(path);
            if path.exists() {
                let value = read_text(&path)?
                    .parse::<f64>()
                    .map_err(|_| format!("{} is not a number", path.display()))?;
                values.insert(key.to_owned(), value);
            }
        }
        let groups = fs::read_dir(&self.root)
            .map_err(|error| error.to_string())?
            .flatten()
            .filter(|entry| {
                entry.path().is_dir()
                    && !matches!(
                        entry.file_name().to_str(),
                        Some("info" | "mon_groups" | "mon_data")
                    )
            })
            .count();
        values.insert("allocation_groups".to_owned(), groups as f64);
        Ok(values)
    }
}

impl Sensor for ResctrlSensor {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: "resctrl_inventory",
            cost: SensorCost::Cheap,
            scope: SensorScope::System,
            requires: "resctrl mounted (Intel RDT or AMD QoS hardware)",
        }
    }

    fn probe(&self) -> Availability {
        match self.inventory() {
            Ok(_) => Availability::Available,
            Err(reason) => Availability::Unavailable(reason),
        }
    }

    fn start(&mut self) -> Result<(), String> {
        match self.probe() {
            Availability::Available => Ok(()),
            Availability::Unavailable(reason) => Err(reason),
        }
    }

    fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
        let values = match self.inventory() {
            Ok(values) => {
                self.health = SensorHealth::Healthy;
                values
            }
            // A failed read is not an inventory with nothing in it.
            Err(reason) => {
                self.health = SensorHealth::Failed(reason);
                BTreeMap::new()
            }
        };
        reading(
            "resctrl_inventory",
            SensorScope::System,
            monotonic_ns,
            values,
            0,
            self.root.display().to_string(),
        )
    }

    fn health(&self) -> SensorHealth {
        self.health.clone()
    }

    fn stop(&mut self) {}
}

#[cfg(test)]
mod numa_tests {
    use super::*;

    fn numastat(system: &Path, node: u32, local: u64) {
        let dir = system.join(format!("node/node{node}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("numastat"), format!("local_node {local}\n")).unwrap();
    }

    #[test]
    fn totals_are_never_subtracted_across_different_nodes() {
        let system =
            std::env::temp_dir().join(format!("stutter-numa-hotplug-{}", std::process::id()));
        let _ = fs::remove_dir_all(&system);
        numastat(&system, 0, 100);
        let mut sensor = NumaSensor::new(&system);
        sensor.start().unwrap();
        sensor.sample(1);
        // A node appears with counters of its own: its history is not this interval's traffic.
        numastat(&system, 1, 5_000);
        assert!(sensor.sample(2).values.is_empty());
        numastat(&system, 1, 5_010);
        assert_eq!(sensor.sample(3).values["local_node_delta"], 10.0);
        let _ = fs::remove_dir_all(&system);
    }
}

#[cfg(test)]
#[path = "memory_domains_tests.rs"]
mod tests;
