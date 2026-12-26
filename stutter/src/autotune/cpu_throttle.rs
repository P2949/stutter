//! The CPU's own thermal-throttle counters. They are the thermal evidence for a CPU action: a GPU temperature says
//! nothing about the cores the action moved work between. Its power-limit counters sit in the same directory, and only
//! exist on a kernel booted with `int_pln_enable`.

use std::{fs, path::Path};

pub(crate) const CPU_ROOT: &str = "/sys/devices/system/cpu";

/// One reading of a cumulative counter family: its sum, and which files it was summed over. Two readings compare only
/// when they cover the same files, so a counter that vanished cannot be offset by one that appeared (A50-03).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Counter {
    pub coverage: u64,
    pub total: u64,
}

#[cfg(test)]
impl Counter {
    /// A reading of one unchanging set of files.
    pub(crate) fn of(total: u64) -> Option<Self> {
        Some(Self { coverage: 1, total })
    }
}

/// What was read beside one interval. `None` for a family that the host does not expose or that could not be read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuCounters {
    pub thermal: Option<Counter>,
    pub power_limit: Option<Counter>,
}

#[cfg(test)]
impl CpuCounters {
    /// Both families read and unchanged.
    pub(crate) fn steady() -> Self {
        Self {
            thermal: Counter::of(0),
            power_limit: Counter::of(0),
        }
    }
}

pub(crate) fn read(root: &Path) -> CpuCounters {
    CpuCounters {
        thermal: read_total(root),
        power_limit: read_power_limit_total(root),
    }
}

/// The cumulative throttle events of every CPU under `root`, or `None` where the host exposes no counter or one that
/// is present cannot be read.
pub(crate) fn read_total(root: &Path) -> Option<Counter> {
    sum_of(root, ["core_throttle_count", "package_throttle_count"])
}

/// The cumulative power-limit notifications of every CPU under `root`, or `None` as for [`read_total`]. The kernel
/// counts an interrupt that reports the limit in force: a rise proves limiting, while a limit that began earlier and
/// was not notified again does not raise it.
pub(crate) fn read_power_limit_total(root: &Path) -> Option<Counter> {
    sum_of(
        root,
        ["core_power_limit_count", "package_power_limit_count"],
    )
}

fn sum_of(root: &Path, counters: [&str; 2]) -> Option<Counter> {
    let mut total = None::<u64>;
    // Order-independent: the directory is listed in no fixed order.
    let mut coverage = 0_u64;
    for entry in fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(index) = name.to_str().and_then(|name| name.strip_prefix("cpu")) else {
            continue;
        };
        if index.is_empty() || !index.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        for counter in counters {
            match fs::read_to_string(entry.path().join("thermal_throttle").join(counter)) {
                Ok(text) => {
                    let value = text.trim().parse::<u64>().ok()?;
                    total = Some(total.unwrap_or(0).saturating_add(value));
                    coverage = coverage.wrapping_add(file_key(index, counter));
                }
                // An offline CPU or a host without this counter.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    total.map(|total| Counter { coverage, total })
}

/// FNV-1a of one counter file's CPU and name.
fn file_key(cpu: &str, counter: &str) -> u64 {
    let bytes = cpu.bytes().chain([0]).chain(counter.bytes());
    bytes.fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_are_summed_and_absent_or_unreadable_ones_are_never_zero() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(read_total(root.path()), None);
        for (cpu, core, package) in [("cpu0", "2", "5"), ("cpu11", "1", "5")] {
            let directory = root.path().join(cpu).join("thermal_throttle");
            fs::create_dir_all(&directory).unwrap();
            fs::write(directory.join("core_throttle_count"), core).unwrap();
            fs::write(directory.join("package_throttle_count"), package).unwrap();
        }
        fs::create_dir_all(root.path().join("cpufreq")).unwrap();
        let totals = || {
            (
                read_total(root.path()).map(|reading| reading.total),
                read_power_limit_total(root.path()).map(|reading| reading.total),
            )
        };
        let before = read_total(root.path()).unwrap();
        assert_eq!(totals(), (Some(13), None));
        fs::write(
            root.path()
                .join("cpu0/thermal_throttle/package_power_limit_count"),
            "7",
        )
        .unwrap();
        assert_eq!(totals(), (Some(13), Some(7)));
        assert_eq!(read_total(root.path()).unwrap(), before);
        // One counter gone and another with its value: the same sum over other files is another reading.
        let gone = root
            .path()
            .join("cpu11/thermal_throttle/package_throttle_count");
        fs::remove_file(gone).unwrap();
        fs::create_dir_all(root.path().join("cpu3/thermal_throttle")).unwrap();
        fs::write(
            root.path()
                .join("cpu3/thermal_throttle/package_throttle_count"),
            "5",
        )
        .unwrap();
        let moved = read_total(root.path()).unwrap();
        assert_eq!(moved.total, before.total);
        assert_ne!(moved.coverage, before.coverage);
        fs::write(
            root.path()
                .join("cpu0/thermal_throttle/core_throttle_count"),
            "x",
        )
        .unwrap();
        assert_eq!(read_total(root.path()), None);
    }
}
