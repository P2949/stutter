//! The CPU's own thermal-throttle counters. They are the thermal evidence for a CPU action: a GPU temperature says
//! nothing about the cores the action moved work between. Its power-limit counters sit in the same directory, and only
//! exist on a kernel booted with `int_pln_enable`.

use std::{collections::BTreeMap, fs, path::Path};

pub(crate) const CPU_ROOT: &str = "/sys/devices/system/cpu";

/// Where a cumulative counter family stands. `total` is how far its files have risen, each compared with its own earlier
/// value, and `coverage` names the unbroken run of readings that rise was seen over. Two readings compare only within one
/// run: a reset, a counter that vanished or appeared, a failed read and a clock stepping back each start another, so none
/// can be offset by the rest (A50-03, A51-06).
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

/// One family's counters by CPU and file name.
type Files = BTreeMap<(String, &'static str), u64>;

const THERMAL: [&str; 2] = ["core_throttle_count", "package_throttle_count"];
/// The kernel counts an interrupt that reports the limit in force: a rise proves limiting, while a limit that began
/// earlier and was not notified again does not raise it.
const POWER_LIMIT: [&str; 2] = ["core_power_limit_count", "package_power_limit_count"];

#[derive(Debug, Default)]
struct Family {
    last: Option<(u64, Files)>,
    run: u64,
    risen: u64,
}

impl Family {
    fn advance(&mut self, origin: u64, at_ms: u64, files: Option<Files>) -> Option<Counter> {
        let Some(files) = files else {
            self.last = None;
            return None;
        };
        let rise = self.last.as_ref().and_then(|(at, before)| {
            if at_ms < *at || before.len() != files.len() {
                return None;
            }
            files.iter().try_fold(0_u64, |rise, (file, value)| {
                Some(rise.saturating_add(value.checked_sub(*before.get(file)?)?))
            })
        });
        match rise {
            Some(rise) => self.risen = self.risen.saturating_add(rise),
            None => self.run = self.run.wrapping_add(1),
        }
        self.last = Some((at_ms, files));
        Some(Counter {
            coverage: origin.wrapping_add(self.run),
            total: self.risen,
        })
    }
}

/// Follows the counters from one reading to the next.
#[derive(Debug)]
pub(crate) struct CounterTracker {
    /// Distinct per tracker, so that readings of two monitor processes never belong to one run.
    origin: u64,
    thermal: Family,
    power_limit: Family,
}

impl Default for CounterTracker {
    fn default() -> Self {
        let origin = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos() as u64);
        Self {
            origin,
            thermal: Family::default(),
            power_limit: Family::default(),
        }
    }
}

impl CounterTracker {
    /// Each family is `None` where the host exposes no counter or one that is present cannot be read.
    pub(crate) fn read(&mut self, root: &Path, at_ms: u64) -> CpuCounters {
        CpuCounters {
            thermal: self
                .thermal
                .advance(self.origin, at_ms, files_of(root, THERMAL)),
            power_limit: self
                .power_limit
                .advance(self.origin, at_ms, files_of(root, POWER_LIMIT)),
        }
    }
}

fn files_of(root: &Path, counters: [&'static str; 2]) -> Option<Files> {
    let mut files = Files::new();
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
                    files.insert((index.to_owned(), counter), value);
                }
                // An offline CPU or a host without this counter.
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    (!files.is_empty()).then_some(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(root: &Path, cpu: &str, counter: &str, value: &str) {
        let directory = root.join(cpu).join("thermal_throttle");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(counter), value).unwrap();
    }

    /// Whether the two readings can be compared, and how far the counters rose between them.
    fn rise(before: CpuCounters, after: CpuCounters) -> Option<u64> {
        let (before, after) = (before.thermal?, after.thermal?);
        (before.coverage == after.coverage).then(|| after.total - before.total)
    }

    #[test]
    fn each_counter_is_compared_with_itself_and_absent_or_unreadable_ones_are_never_zero() {
        let root = tempfile::tempdir().unwrap();
        let mut tracker = CounterTracker::default();
        assert_eq!(tracker.read(root.path(), 0), CpuCounters::default());
        fs::create_dir_all(root.path().join("cpufreq")).unwrap();
        set(root.path(), "cpu0", THERMAL[0], "4");
        set(root.path(), "cpu11", THERMAL[0], "0");
        let first = tracker.read(root.path(), 1);
        assert_eq!(first.power_limit, None);
        set(root.path(), "cpu11", THERMAL[0], "3");
        let second = tracker.read(root.path(), 2);
        assert_eq!(rise(first, second), Some(3));

        // One counter reset while another rose by as much: the sum is unchanged and proves nothing.
        set(root.path(), "cpu0", THERMAL[0], "0");
        set(root.path(), "cpu11", THERMAL[0], "7");
        let reset = tracker.read(root.path(), 3);
        assert_eq!(rise(second, reset), None);
        assert_eq!(rise(reset, tracker.read(root.path(), 4)), Some(0));

        // A CPU gone and another back with the same value.
        let held = tracker.read(root.path(), 5);
        fs::remove_dir_all(root.path().join("cpu11")).unwrap();
        set(root.path(), "cpu3", THERMAL[0], "7");
        let moved = tracker.read(root.path(), 6);
        assert_eq!(rise(held, moved), None);

        // A clock stepping back, then a failed read, each end the run.
        assert_eq!(rise(moved, tracker.read(root.path(), 2)), None);
        let settled = tracker.read(root.path(), 7);
        set(root.path(), "cpu3", THERMAL[0], "x");
        assert_eq!(tracker.read(root.path(), 8).thermal, None);
        set(root.path(), "cpu3", THERMAL[0], "7");
        assert_eq!(rise(settled, tracker.read(root.path(), 9)), None);
        // Another tracker, as another monitor process has, starts its own run.
        let other = CounterTracker::default().read(root.path(), 10);
        assert_eq!(rise(tracker.read(root.path(), 10), other), None);
    }
}
