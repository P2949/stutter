use std::{collections::HashMap, fs, path::PathBuf};

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct PsiSnapshot {
    pub cpu_some_avg10: f64,
    pub cpu_some_total_us: u64,
    pub mem_some_avg10: f64,
    pub mem_some_total_us: u64,
    pub mem_full_avg10: f64,
    pub mem_full_total_us: u64,
    pub io_some_avg10: f64,
    pub io_some_total_us: u64,
    pub io_full_avg10: f64,
    pub io_full_total_us: u64,
    /// The memory pressure file was read; without it the memory values are unknown, not zero.
    #[serde(default)]
    pub mem_read: bool,
    /// The same for the CPU and I/O pressure files.
    #[serde(default)]
    pub cpu_read: bool,
    #[serde(default)]
    pub io_read: bool,
    /// Pages swapped in and out since boot, `None` when /proc/vmstat could not be read.
    #[serde(default)]
    pub swapped_pages_total: Option<u64>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct PsiDelta {
    pub snapshot: PsiSnapshot,
    pub mem_stall_delta_us: Option<u64>,
    pub cpu_stall_delta_us: Option<u64>,
    pub io_stall_delta_us: Option<u64>,
    pub mem_stall_spike: bool,
    #[serde(default)]
    pub swapped_pages_delta: Option<u64>,
}

pub const MEM_STALL_SPIKE_THRESHOLD_US: u64 = 100_000;

pub struct PsiReader {
    proc_root: PathBuf,
    prev_snapshot: Option<PsiSnapshot>,
}

impl PsiReader {
    pub fn new() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            prev_snapshot: None,
        }
    }

    #[cfg(test)]
    pub fn with_root(root: PathBuf) -> Self {
        Self {
            proc_root: root,
            prev_snapshot: None,
        }
    }

    pub fn read(&self) -> anyhow::Result<PsiSnapshot> {
        let mut snapshot = PsiSnapshot::default();

        if let Ok(cpu) = self.read_file("pressure/cpu")
            && let Some(some) = cpu.get("some")
        {
            snapshot.cpu_read = true;
            snapshot.cpu_some_avg10 = some.avg10;
            snapshot.cpu_some_total_us = some.total;
        }

        snapshot.swapped_pages_total = self.read_swapped_pages();

        if let Ok(mem) = self.read_file("pressure/memory") {
            snapshot.mem_read = mem.contains_key("some");
            if let Some(some) = mem.get("some") {
                snapshot.mem_some_avg10 = some.avg10;
                snapshot.mem_some_total_us = some.total;
            }
            if let Some(full) = mem.get("full") {
                snapshot.mem_full_avg10 = full.avg10;
                snapshot.mem_full_total_us = full.total;
            }
        }

        if let Ok(io) = self.read_file("pressure/io") {
            snapshot.io_read = io.contains_key("some");
            if let Some(some) = io.get("some") {
                snapshot.io_some_avg10 = some.avg10;
                snapshot.io_some_total_us = some.total;
            }
            if let Some(full) = io.get("full") {
                snapshot.io_full_avg10 = full.avg10;
                snapshot.io_full_total_us = full.total;
            }
        }

        Ok(snapshot)
    }

    pub fn read_with_delta(&mut self) -> anyhow::Result<PsiDelta> {
        let snapshot = self.read()?;
        let previous = self.prev_snapshot.as_ref();
        let mem_stall_delta_us = previous.map(|prev| {
            snapshot
                .mem_some_total_us
                .saturating_sub(prev.mem_some_total_us)
        });
        let cpu_stall_delta_us = previous.map(|prev| {
            snapshot
                .cpu_some_total_us
                .saturating_sub(prev.cpu_some_total_us)
        });
        let io_stall_delta_us = previous.map(|prev| {
            snapshot
                .io_some_total_us
                .saturating_sub(prev.io_some_total_us)
        });
        let mem_stall_spike = mem_stall_delta_us.unwrap_or(0) > MEM_STALL_SPIKE_THRESHOLD_US;

        let swapped_pages_delta = previous.and_then(|prev| {
            Some(
                snapshot
                    .swapped_pages_total?
                    .saturating_sub(prev.swapped_pages_total?),
            )
        });

        self.prev_snapshot = Some(snapshot.clone());

        Ok(PsiDelta {
            snapshot,
            mem_stall_delta_us,
            cpu_stall_delta_us,
            io_stall_delta_us,
            mem_stall_spike,
            swapped_pages_delta,
        })
    }

    fn read_swapped_pages(&self) -> Option<u64> {
        let content = fs::read_to_string(self.proc_root.join("vmstat")).ok()?;
        let counter = |name: &str| {
            content.lines().find_map(|line| {
                let (key, value) = line.split_once(' ')?;
                (key == name).then(|| value.trim().parse::<u64>().ok())?
            })
        };
        Some(counter("pswpin")?.saturating_add(counter("pswpout")?))
    }

    fn read_file(&self, rel_path: &str) -> anyhow::Result<HashMap<String, PsiLine>> {
        let content = fs::read_to_string(self.proc_root.join(rel_path))?;
        let mut results = HashMap::new();

        for line in content.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 5 {
                log::debug!("psi_line_too_short path={} line={:?}", rel_path, line);
                continue;
            }

            let kind = parts[0].to_owned();
            let mut avg10 = 0.0;
            let mut total = 0;

            for part in &parts[1..] {
                if let Some(val) = part.strip_prefix("avg10=") {
                    avg10 = val.parse().unwrap_or(0.0);
                } else if let Some(val) = part.strip_prefix("total=") {
                    total = val.parse().unwrap_or(0);
                }
            }

            results.insert(kind, PsiLine { avg10, total });
        }

        Ok(results)
    }
}

impl Default for PsiReader {
    fn default() -> Self {
        Self::new()
    }
}

struct PsiLine {
    avg10: f64,
    total: u64,
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    #[test]
    fn parses_psi_files() {
        let dir = std::env::temp_dir().join(format!("stutter-psi-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pressure_dir = dir.join("pressure");
        fs::create_dir_all(&pressure_dir).unwrap();

        fs::write(
            pressure_dir.join("cpu"),
            "some avg10=1.23 avg60=4.56 avg300=7.89 total=1000\n",
        )
        .unwrap();

        fs::write(
            pressure_dir.join("memory"),
            "some avg10=0.10 avg60=0.20 avg300=0.30 total=2000\nfull avg10=0.05 avg60=0.06 avg300=0.07 total=500\n",
        )
        .unwrap();

        fs::write(
            pressure_dir.join("io"),
            "some avg10=10.00 avg60=11.00 avg300=12.00 total=3000\nfull avg10=5.00 avg60=6.00 avg300=7.00 total=1500\n",
        )
        .unwrap();

        let reader = PsiReader::with_root(dir.clone());
        let snapshot = reader.read().unwrap();

        assert_eq!(snapshot.cpu_some_avg10, 1.23);
        assert_eq!(snapshot.cpu_some_total_us, 1000);
        assert_eq!(snapshot.mem_some_avg10, 0.10);
        assert_eq!(snapshot.mem_some_total_us, 2000);
        assert_eq!(snapshot.mem_full_avg10, 0.05);
        assert_eq!(snapshot.mem_full_total_us, 500);
        assert_eq!(snapshot.io_some_avg10, 10.00);
        assert_eq!(snapshot.io_some_total_us, 3000);
        assert_eq!(snapshot.io_full_avg10, 5.00);
        assert_eq!(snapshot.io_full_total_us, 1500);
    }

    #[test]
    fn read_with_delta_reports_memory_stall_spikes() {
        let dir =
            std::env::temp_dir().join(format!("stutter-psi-delta-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let pressure_dir = dir.join("pressure");
        fs::create_dir_all(&pressure_dir).unwrap();

        fs::write(
            pressure_dir.join("cpu"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=10\n",
        )
        .unwrap();
        fs::write(
            pressure_dir.join("memory"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=1000\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();
        fs::write(
            pressure_dir.join("io"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=20\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();

        fs::write(dir.join("vmstat"), "pswpin 5\npswpout 7\n").unwrap();
        let mut reader = PsiReader::with_root(dir.clone());
        let first = reader.read_with_delta().unwrap();
        assert_eq!(first.mem_stall_delta_us, None);
        assert!(first.snapshot.mem_read);
        assert_eq!(first.swapped_pages_delta, None);
        fs::write(dir.join("vmstat"), "pswpin 6\npswpout 9\n").unwrap();
        assert!(!first.mem_stall_spike);

        fs::write(
            pressure_dir.join("memory"),
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=151001\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        )
        .unwrap();

        let second = reader.read_with_delta().unwrap();
        assert_eq!(second.mem_stall_delta_us, Some(150_001));
        assert!(second.mem_stall_spike);
        assert_eq!(second.swapped_pages_delta, Some(3));
        fs::remove_file(pressure_dir.join("memory")).unwrap();
        assert!(!reader.read_with_delta().unwrap().snapshot.mem_read);

        fs::remove_dir_all(dir).ok();
    }
}
