//! Out-of-memory guard state for the user's session: `memory.events` of the user slice.
//!
//! A kill, a throttle-at-`memory.high` or a hit of `memory.max` in the session is a reason to stop
//! trusting a comparison and never a reason to tune anything. The daemon's mere presence (oomd,
//! uresourced) does not prove it owns a cgroup; this reads the cgroup's own counters.
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use super::{
    Availability, Sensor, SensorCost, SensorDescriptor, SensorHealth, SensorReading, SensorScope,
};
use crate::autotune::objective::ObjectiveSignalQuality;

/// The counters watched, in `memory.events`.
const REQUIRED_COUNTERS: [&str; 5] = ["low", "high", "max", "oom", "oom_kill"];
const OPTIONAL_COUNTERS: [&str; 1] = ["oom_group_kill"];

/// The `user-<uid>.slice` cgroup directory for `uid`, from the cgroup file of a process in the
/// session (`0::/user.slice/user-1000.slice/...`). A process outside its user slice has no
/// session guard path; its system service cgroup would guard the wrong workload.
pub fn session_cgroup_dir(cgroup_root: &Path, proc_cgroup: &str, uid: u32) -> Option<PathBuf> {
    let path = proc_cgroup
        .lines()
        .find_map(|line| line.strip_prefix("0::"))?
        .trim();
    let slice = format!("user-{uid}.slice");
    let parts: Vec<_> = path.split('/').filter(|part| !part.is_empty()).collect();
    if parts.first().copied() != Some("user.slice") || parts.get(1).copied() != Some(slice.as_str())
    {
        return None;
    }
    let position = 1;
    let relative: PathBuf = parts[..=position].iter().collect();
    Some(cgroup_root.join(relative))
}

fn read_events(dir: &Path) -> Option<BTreeMap<String, u64>> {
    let text = fs::read_to_string(dir.join("memory.events")).ok()?;
    let mut values = BTreeMap::new();
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let key = fields.next()?;
        if !REQUIRED_COUNTERS.contains(&key) && !OPTIONAL_COUNTERS.contains(&key) {
            return None;
        }
        let value = fields.next()?.parse().ok()?;
        if fields.next().is_some() || values.insert(key.to_owned(), value).is_some() {
            return None;
        }
    }
    REQUIRED_COUNTERS
        .iter()
        .all(|key| values.contains_key(*key))
        .then_some(values)
}

pub struct OomGuardSensor {
    dir: Option<PathBuf>,
    unavailable_reason: Option<String>,
    previous: Option<BTreeMap<String, u64>>,
    health: SensorHealth,
}

impl OomGuardSensor {
    pub fn new(cgroup_dir: PathBuf) -> Self {
        Self {
            dir: Some(cgroup_dir),
            unavailable_reason: None,
            previous: None,
            health: SensorHealth::Healthy,
        }
    }

    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            dir: None,
            unavailable_reason: Some(reason.into()),
            previous: None,
            health: SensorHealth::Healthy,
        }
    }
}

impl Sensor for OomGuardSensor {
    fn descriptor(&self) -> SensorDescriptor {
        SensorDescriptor {
            id: "oom_guard",
            cost: SensorCost::Cheap,
            scope: SensorScope::Cgroup,
            requires: "cgroup v2 memory.events of the user slice",
        }
    }

    fn probe(&self) -> Availability {
        if self.dir.as_deref().and_then(read_events).is_some() {
            Availability::Available
        } else {
            Availability::Unavailable(format!(
                "{}/memory.events is not readable or complete",
                self.dir.as_deref().map_or_else(
                    || "session cgroup unavailable".to_owned(),
                    |path| path.display().to_string()
                )
            ))
        }
    }

    fn start(&mut self) -> Result<(), String> {
        match self.probe() {
            Availability::Available => {
                self.previous = self.dir.as_deref().and_then(read_events);
                Ok(())
            }
            Availability::Unavailable(reason) => {
                let reason = self.unavailable_reason.clone().unwrap_or(reason);
                self.health = SensorHealth::Failed(reason.clone());
                Err(reason)
            }
        }
    }

    fn sample(&mut self, monotonic_ns: u64) -> SensorReading {
        let mut values = BTreeMap::new();
        let mut lost = 0;
        let mut degraded = None;
        match self.dir.as_deref().and_then(read_events) {
            None => {
                self.previous = None;
                lost = 1;
                degraded = Some("memory.events became unreadable or malformed".to_owned());
            }
            Some(now) => {
                if let Some(before) = &self.previous {
                    if before.keys().ne(now.keys()) {
                        lost = 1;
                        degraded = Some("memory.events counter set changed".to_owned());
                    }
                    for (key, after) in &now {
                        if let Some(was) = before.get(key)
                            && after >= was
                        {
                            values.insert(format!("{key}_delta"), (after - was) as f64);
                        } else {
                            lost += 1;
                            degraded =
                                Some(format!("memory.events {key} reset or baseline missing"));
                        }
                    }
                } else {
                    lost = 1;
                    degraded = Some("memory.events baseline is unavailable".to_owned());
                }
                self.previous = Some(now);
            }
        }
        self.health = degraded.map_or(SensorHealth::Healthy, SensorHealth::Degraded);
        SensorReading {
            sensor: "oom_guard".to_owned(),
            monotonic_ns,
            scope: SensorScope::Cgroup,
            quality: if lost > 0
                || REQUIRED_COUNTERS
                    .iter()
                    .any(|counter| !values.contains_key(&format!("{counter}_delta")))
            {
                ObjectiveSignalQuality::Missing
            } else {
                ObjectiveSignalQuality::Direct
            },
            values,
            lost,
            provenance: self.dir.as_deref().map_or_else(
                || "session cgroup unavailable".to_owned(),
                |path| format!("{}/memory.events", path.display()),
            ),
        }
    }

    fn health(&self) -> SensorHealth {
        self.health.clone()
    }

    fn stop(&mut self) {
        self.previous = None;
    }
}

/// Why the session's memory guard fired in `readings`, if it did: any kill, OOM event, `memory.max`
/// hit or `memory.high` throttle in the interval. A running experiment is not trustworthy past
/// this, so the runtime restores and invalidates it. It is a safety stop, never a tuning input.
pub fn memory_guard_event(readings: &[SensorReading]) -> Option<String> {
    let reading = readings
        .iter()
        .find(|reading| reading.sensor == "oom_guard")?;
    if reading.quality != ObjectiveSignalQuality::Direct
        || reading.lost > 0
        || REQUIRED_COUNTERS
            .iter()
            .any(|counter| !reading.values.contains_key(&format!("{counter}_delta")))
    {
        return Some("oom_guard counters are missing, malformed, reset, or stale".to_owned());
    }
    [
        "oom_kill_delta",
        "oom_group_kill_delta",
        "oom_delta",
        "max_delta",
        "high_delta",
    ]
    .into_iter()
    .find_map(|key| {
        let count = reading
            .values
            .get(key)
            .copied()
            .filter(|count| *count > 0.0)?;
        Some(format!("{key} = {count} in the interval"))
    })
}

/// The user's session slice for `uid` when the controller itself runs outside it (a system service that runs as the
/// user): the session is what the guard protects, wherever the controller happens to live. `None` unless the slice
/// exists and carries the memory counters.
pub fn user_slice_dir(cgroup_root: &Path, uid: u32) -> Option<PathBuf> {
    let dir = cgroup_root.join(format!("user.slice/user-{uid}.slice"));
    read_events(&dir).map(|_| dir)
}

#[cfg(test)]
mod user_slice_tests {
    use super::*;

    #[test]
    fn a_system_service_running_as_the_user_still_guards_the_users_session_slice() {
        let root = tempfile::tempdir().unwrap();
        // No slice, or one without the counters: no guard path (the sensor stays unavailable and mutation blocked).
        assert!(user_slice_dir(root.path(), 1000).is_none());
        let slice = root.path().join("user.slice/user-1000.slice");
        fs::create_dir_all(&slice).unwrap();
        assert!(user_slice_dir(root.path(), 1000).is_none());
        fs::write(
            slice.join("memory.events"),
            "low 0\nhigh 0\nmax 0\noom 0\noom_kill 0\noom_group_kill 0\n",
        )
        .unwrap();
        assert_eq!(user_slice_dir(root.path(), 1000), Some(slice));
        // Another user's slice is never this user's guard.
        assert!(user_slice_dir(root.path(), 1001).is_none());
    }
}
