//! The context signature a stored experiment is keyed on.
//!
//! It joins the system inventory hash, the topology-v2 fingerprint (cache domains, capacity, NUMA,
//! GPU locality, the CPUs the target's cgroup may use) and the boot environment's context hash (kernel,
//! preemption, isolation, microcode, scheduler). A hotplug, a cpuset change, a different kernel or a
//! new isolation setup therefore gives a different key, and an old result is not transferred. It is
//! recomputed at most once per `TTL`, never per tick.
use std::{
    path::{Component, Path},
    time::{Duration, Instant},
};

use super::AutotuneRuntime;
use crate::{
    boot_environment::BootEnvironment,
    topology::{TopologyModel, parse_cpu_list},
    topology_v2::TopologyV2,
};

const TTL: Duration = Duration::from_secs(60);
/// Stands for every topology that could not be read, so it identifies none of them.
pub(crate) const UNKNOWN_TOPOLOGY: &str = "unknown-topology";

/// How the three parts are joined; a pure function so the format is fixed and testable.
pub(super) fn compose(
    inventory_hash: &str,
    topology_fingerprint: &str,
    context_hash: &str,
) -> String {
    format!("{inventory_hash}+{topology_fingerprint}+{context_hash}")
}

/// The effective cpuset of `cgroup`, or of its nearest ancestor that has one. The cpuset is read
/// rather than a task's affinity so that a kept affinity action does not change the key.
pub(super) fn cgroup_cpus(root: &Path, cgroup: &str) -> Option<Vec<u32>> {
    let relative = Path::new(cgroup.trim_start_matches('/'));
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    relative.ancestors().find_map(|ancestor| {
        let list =
            std::fs::read_to_string(root.join(ancestor).join("cpuset.cpus.effective")).ok()?;
        parse_cpu_list(list.trim()).ok()
    })
}

fn compute(inventory_hash: &str, cgroup: Option<&str>) -> String {
    compute_at(Path::new("/sys/devices/system"), inventory_hash, cgroup)
}

fn compute_at(system: &Path, inventory_hash: &str, cgroup: Option<&str>) -> String {
    let environment =
        BootEnvironment::read_at(Path::new("/proc"), Path::new("/sys"), Path::new("/run"));
    let Ok(base) = TopologyModel::read_at(system) else {
        // Still a full key, so cooldowns recorded here keep applying. It never carries credit: see `grants_credit`.
        return compose(inventory_hash, UNKNOWN_TOPOLOGY, &environment.context_hash);
    };
    let effective = cgroup
        .and_then(|cgroup| cgroup_cpus(Path::new("/sys/fs/cgroup"), cgroup))
        .unwrap_or_else(|| base.online_cpu_ids());
    let topology = TopologyV2::read_at(system, Path::new("/sys/class"), &base, effective);
    compose(
        inventory_hash,
        &topology.fingerprint,
        &environment.context_hash,
    )
}

/// What a cached signature depends on that can change while the inventory does not: which CPUs are online and which
/// the target's cgroup may use. Two small reads, so a hotplug or cpuset change is seen on the next tick.
fn cache_key(system: &Path, cgroups: &Path, inventory_hash: &str, cgroup: Option<&str>) -> String {
    let online = std::fs::read_to_string(system.join("cpu/online")).unwrap_or_default();
    let allowed = cgroup.and_then(|cgroup| cgroup_cpus(cgroups, cgroup));
    format!(
        "{inventory_hash}\n{}\n{}\n{allowed:?}",
        cgroup.unwrap_or(""),
        online.trim()
    )
}

/// The cached value while it is younger than `TTL` and its key is unchanged.
fn cached(
    cache: &mut Option<(Instant, String, String)>,
    key: String,
    value: impl FnOnce() -> String,
) -> String {
    let now = Instant::now();
    if let Some((at, for_key, value)) = cache.as_ref()
        && now.duration_since(*at) < TTL
        && *for_key == key
    {
        return value.clone();
    }
    let value = value();
    *cache = Some((now, key, value.clone()));
    value
}

impl AutotuneRuntime {
    /// The signature for `inventory_hash`, cached for `TTL` so sysfs is not walked every tick.
    pub(super) fn context_signature(&self, inventory_hash: &str, cgroup: Option<&str>) -> String {
        let Ok(mut cache) = self.context_cache.lock() else {
            return compute(inventory_hash, cgroup);
        };
        let key = cache_key(
            Path::new("/sys/devices/system"),
            Path::new("/sys/fs/cgroup"),
            inventory_hash,
            cgroup,
        );
        cached(&mut cache, key, || compute(inventory_hash, cgroup))
    }
}

#[cfg(test)]
mod unknown_tests {
    #[test]
    fn an_unreadable_topology_is_marked_as_unknown_and_a_readable_one_is_not() {
        let empty = tempfile::tempdir().unwrap();
        assert!(
            super::compute_at(empty.path(), "inventory", None).contains(super::UNKNOWN_TOPOLOGY)
        );
        let system = std::path::Path::new("/sys/devices/system");
        assert!(
            !super::compute_at(system, "inventory", None).contains(super::UNKNOWN_TOPOLOGY),
            "this host's topology was not readable"
        );
    }
}

#[cfg(test)]
mod cache_tests {
    use super::{cache_key, cached};

    #[test]
    fn an_unchanged_key_is_answered_from_the_cache() {
        let mut cache = None;
        assert_eq!(cached(&mut cache, "a".into(), || "one".into()), "one");
        assert_eq!(cached(&mut cache, "a".into(), || "two".into()), "one");
        assert_eq!(cached(&mut cache, "b".into(), || "two".into()), "two");
    }

    #[test]
    fn a_hotplug_or_cpuset_change_changes_the_key_at_once() {
        let system = tempfile::tempdir().unwrap();
        let cgroups = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(system.path().join("cpu")).unwrap();
        std::fs::create_dir_all(cgroups.path().join("game")).unwrap();
        let online = system.path().join("cpu/online");
        let cpus = cgroups.path().join("game/cpuset.cpus.effective");
        std::fs::write(&online, "0-7\n").unwrap();
        std::fs::write(&cpus, "0-7\n").unwrap();
        let key = || cache_key(system.path(), cgroups.path(), "inventory", Some("/game"));
        let first = key();
        assert_eq!(key(), first);
        std::fs::write(&cpus, "0-3\n").unwrap();
        let narrowed = key();
        assert_ne!(narrowed, first);
        std::fs::write(&online, "0-5\n").unwrap();
        assert_ne!(key(), narrowed);
    }
}
