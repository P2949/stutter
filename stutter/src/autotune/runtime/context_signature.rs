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
    let system = Path::new("/sys/devices/system");
    let environment =
        BootEnvironment::read_at(Path::new("/proc"), Path::new("/sys"), Path::new("/run"));
    let Ok(base) = TopologyModel::read_at(system) else {
        // Still a full key, so a result from an unreadable topology only matches its own kind.
        return compose(
            inventory_hash,
            "unknown-topology",
            &environment.context_hash,
        );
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

impl AutotuneRuntime {
    /// The signature for `inventory_hash`, cached for `TTL` so sysfs is not walked every tick.
    pub(super) fn context_signature(&self, inventory_hash: &str, cgroup: Option<&str>) -> String {
        let cache_key = format!("{inventory_hash}\n{}", cgroup.unwrap_or(""));
        let Ok(mut cache) = self.context_cache.lock() else {
            return compute(inventory_hash, cgroup);
        };
        let now = Instant::now();
        if let Some((at, for_key, value)) = cache.as_ref()
            && now.duration_since(*at) < TTL
            && *for_key == cache_key
        {
            return value.clone();
        }
        let value = compute(inventory_hash, cgroup);
        *cache = Some((now, cache_key, value.clone()));
        value
    }
}
