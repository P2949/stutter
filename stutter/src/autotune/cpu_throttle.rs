//! The CPU's own thermal-throttle counters. They are the thermal evidence for a CPU action: a GPU temperature says
//! nothing about the cores the action moved work between. Its power-limit counters sit in the same directory, and only
//! exist on a kernel booted with `int_pln_enable`.

use std::{fs, path::Path};

pub(crate) const CPU_ROOT: &str = "/sys/devices/system/cpu";

/// The cumulative throttle events of every CPU under `root`, or `None` where the host exposes no counter or one that
/// is present cannot be read.
pub(crate) fn read_total(root: &Path) -> Option<u64> {
    sum_of(root, ["core_throttle_count", "package_throttle_count"])
}

/// The cumulative power-limit notifications of every CPU under `root`, or `None` as for [`read_total`]. The kernel
/// counts an interrupt that reports the limit in force: a rise proves limiting, while a limit that began earlier and
/// was not notified again does not raise it.
pub(crate) fn read_power_limit_total(root: &Path) -> Option<u64> {
    sum_of(
        root,
        ["core_power_limit_count", "package_power_limit_count"],
    )
}

fn sum_of(root: &Path, counters: [&str; 2]) -> Option<u64> {
    let mut total = None::<u64>;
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
                }
                // An offline CPU or a host without this counter.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    total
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
        assert_eq!(read_total(root.path()), Some(13));
        assert_eq!(read_power_limit_total(root.path()), None);
        fs::write(
            root.path()
                .join("cpu0/thermal_throttle/package_power_limit_count"),
            "7",
        )
        .unwrap();
        assert_eq!(read_power_limit_total(root.path()), Some(7));
        assert_eq!(read_total(root.path()), Some(13));
        fs::write(
            root.path()
                .join("cpu0/thermal_throttle/core_throttle_count"),
            "x",
        )
        .unwrap();
        assert_eq!(read_total(root.path()), None);
    }
}
