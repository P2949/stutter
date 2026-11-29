//! Host facts the crosswalk observes, read from the kernel's own files while an attempt runs (never assumed). Each fact has
//! a counter name the resident window carries and a rule for what counts as one look that showed it:
//!
//! * `topology_samples` (5.9): the online CPU list and a CPU's thread siblings are readable;
//! * `single_numa_samples` (5.19): the online node list is exactly one node, so no inter-node migration is possible;
//! * `memory_guard_samples` (5.20): memory PSI, swap and the OOM-kill counter are all readable;
//! * `irq_placement_samples` (5.18): the interrupt table and the default affinity mask are readable;
//! * `power_policy_samples` (5.16): a CPU's scaling governor and energy-performance preference are readable;
//! * `sched_ext_samples` (5.6): the sched_ext state file names a state;
//! * `damon_samples` (5.8): the DAMON admin interface reports its kdamond count;
//! * `resctrl_absent_samples` (5.24): the CPU flags are readable and show no RDT allocation;
//! * `io_pressure_samples` (5.26): the IO and CPU pressure files are readable.
//! * `boot_cmdline_samples` (extra.boot): the kernel command line (where nohz_full, isolcpus and rcu_nocbs would show) is readable;
//!
//! The root is a parameter so the files can be a fixture's; production reads `/`. A file that is absent, unreadable or not
//! in the expected shape counts for nothing.

use std::{io::Read, path::Path};

const MAX_BYTES: u64 = 64 * 1024;

/// What one look at the host showed: for each counter, whether this look counts.
pub type HostReadings = Vec<(&'static str, bool)>;

fn read(root: &Path, relative: &str) -> Option<String> {
    let mut text = String::new();
    std::fs::File::open(root.join(relative))
        .ok()?
        .take(MAX_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

fn nonempty(root: &Path, relative: &str) -> bool {
    read(root, relative).is_some_and(|text| !text.trim().is_empty())
}

fn pressure(root: &Path, relative: &str) -> bool {
    read(root, relative).is_some_and(|text| text.starts_with("some "))
}

/// Look at the host's files under `root`.
pub fn readings(root: &Path) -> HostReadings {
    let cpu = "sys/devices/system/cpu";
    let flags = read(root, "proc/cpuinfo").and_then(|text| {
        text.lines()
            .find(|line| line.starts_with("flags"))
            .map(str::to_owned)
    });
    vec![
        (
            "topology_samples",
            nonempty(root, &format!("{cpu}/online"))
                && nonempty(root, &format!("{cpu}/cpu0/topology/thread_siblings_list")),
        ),
        (
            "single_numa_samples",
            read(root, "sys/devices/system/node/online").is_some_and(|text| text.trim() == "0"),
        ),
        (
            "memory_guard_samples",
            pressure(root, "proc/pressure/memory")
                && read(root, "proc/swaps").is_some()
                && read(root, "proc/vmstat")
                    .is_some_and(|text| text.lines().any(|line| line.starts_with("oom_kill "))),
        ),
        (
            "irq_placement_samples",
            read(root, "proc/interrupts").is_some_and(|text| text.lines().count() > 1)
                && nonempty(root, "proc/irq/default_smp_affinity"),
        ),
        (
            "power_policy_samples",
            nonempty(root, &format!("{cpu}/cpu0/cpufreq/scaling_governor"))
                && nonempty(
                    root,
                    &format!("{cpu}/cpu0/cpufreq/energy_performance_preference"),
                ),
        ),
        (
            "sched_ext_samples",
            nonempty(root, "sys/kernel/sched_ext/state"),
        ),
        (
            "damon_samples",
            read(root, "sys/kernel/mm/damon/admin/kdamonds/nr_kdamonds")
                .is_some_and(|text| text.trim().parse::<u32>().is_ok()),
        ),
        (
            "resctrl_absent_samples",
            flags.is_some_and(|line| !line.split_whitespace().any(|flag| flag == "rdt_a"))
                && !root.join("sys/fs/resctrl/schemata").exists(),
        ),
        ("boot_cmdline_samples", nonempty(root, "proc/cmdline")),
        (
            "io_pressure_samples",
            pressure(root, "proc/pressure/io") && pressure(root, "proc/pressure/cpu"),
        ),
    ]
}

#[cfg(test)]
#[path = "host_probe_tests.rs"]
mod tests;

/// The DRM render nodes the process holds open (`renderD128`, ...), from its descriptor links under `root`: the device
/// the game can render on, read from the kernel and not from any sampler.
pub fn render_nodes(root: &std::path::Path, pid: u32) -> std::collections::BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(root.join(format!("proc/{pid}/fd"))) else {
        return Default::default();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_link(entry.path()).ok())
        .filter(|target| target.parent() == Some(std::path::Path::new("/dev/dri")))
        .filter_map(|target| target.file_name()?.to_str().map(str::to_owned))
        .filter(|name| name.starts_with("renderD"))
        .collect()
}

/// The prefix of the counter that names the hardware behind a render node.
pub const HARDWARE: &str = "gpu_hardware:";

/// The device and driver behind a render node, as the kernel's links name them (`0000:03:00.0 amdgpu`): a node name alone
/// does not say which adapter it was.
pub fn hardware(root: &std::path::Path, node: &str) -> Option<String> {
    let device = root.join(format!("sys/class/drm/{node}/device"));
    let linked = |path: std::path::PathBuf| {
        std::fs::read_link(path)
            .ok()?
            .file_name()?
            .to_str()
            .map(str::to_owned)
    };
    Some(format!(
        "{} {}",
        linked(device.clone())?,
        linked(device.join("driver"))?
    ))
}

/// Count one look at the host under `root` into `counters`: what the host's files show, and the hardware behind each of
/// the game's render nodes.
pub fn tally(
    counters: &mut std::collections::BTreeMap<String, u64>,
    root: Option<&std::path::Path>,
    nodes: &std::collections::BTreeSet<String>,
) {
    // A test that names no host root has no hardware to read: its render nodes get a fixture identity.
    #[cfg(test)]
    let fixture = root.is_none();
    #[cfg(not(test))]
    let fixture = false;
    let root = root.unwrap_or(std::path::Path::new("/"));
    for (name, counted) in readings(root) {
        let slot = counters.entry(name.to_owned()).or_insert(0);
        *slot = slot.saturating_add(u64::from(counted));
    }
    for node in nodes {
        let identity = if fixture {
            Some("0000:00:00.0 fixture".to_owned())
        } else {
            hardware(root, node)
        };
        if let Some(identity) = identity {
            let slot = counters
                .entry(format!("{HARDWARE}{node}={identity}"))
                .or_insert(0);
            *slot = slot.saturating_add(1);
        }
    }
}

#[cfg(test)]
mod hardware_tests {
    use super::*;

    #[test]
    fn a_render_node_is_named_by_the_device_and_driver_it_links_to() {
        let root = tempfile::tempdir().unwrap();
        let node = root.path().join("sys/class/drm/renderD128");
        let pci = root.path().join("devices/0000:03:00.0");
        std::fs::create_dir_all(&node).unwrap();
        std::fs::create_dir_all(&pci).unwrap();
        std::os::unix::fs::symlink(&pci, node.join("device")).unwrap();
        assert_eq!(hardware(root.path(), "renderD128"), None, "no driver bound");
        std::os::unix::fs::symlink("/sys/bus/pci/drivers/amdgpu", pci.join("driver")).unwrap();
        assert_eq!(
            hardware(root.path(), "renderD128").as_deref(),
            Some("0000:03:00.0 amdgpu")
        );
        let mut counters = Default::default();
        tally(
            &mut counters,
            Some(root.path()),
            &["renderD128".to_owned()].into(),
        );
        assert_eq!(
            counters.get("gpu_hardware:renderD128=0000:03:00.0 amdgpu"),
            Some(&1)
        );
    }
}
