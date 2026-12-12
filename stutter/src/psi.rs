use std::{fs, path::PathBuf};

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
    /// The `full` line of the memory and I/O files was present and valid.
    #[serde(default)]
    pub mem_full_read: bool,
    #[serde(default)]
    pub io_full_read: bool,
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
            && let Some(some) = cpu.some
        {
            snapshot.cpu_read = true;
            snapshot.cpu_some_avg10 = some.avg10;
            snapshot.cpu_some_total_us = some.total;
        }

        snapshot.swapped_pages_total = self.read_swapped_pages();

        if let Ok(mem) = self.read_file("pressure/memory")
            && let Some(some) = mem.some
        {
            snapshot.mem_read = true;
            snapshot.mem_some_avg10 = some.avg10;
            snapshot.mem_some_total_us = some.total;
            if let Some(full) = mem.full {
                snapshot.mem_full_read = true;
                snapshot.mem_full_avg10 = full.avg10;
                snapshot.mem_full_total_us = full.total;
            }
        }

        if let Ok(io) = self.read_file("pressure/io")
            && let Some(some) = io.some
        {
            snapshot.io_read = true;
            snapshot.io_some_avg10 = some.avg10;
            snapshot.io_some_total_us = some.total;
            if let Some(full) = io.full {
                snapshot.io_full_read = true;
                snapshot.io_full_avg10 = full.avg10;
                snapshot.io_full_total_us = full.total;
            }
        }

        Ok(snapshot)
    }

    /// Reads and differences against the previous reading. A delta exists only between two consecutive valid readings
    /// of the same channel whose counter did not step back; any gap or reset yields no delta and the current reading
    /// becomes the new baseline, so an unreadable interval is never shown as zero and then as one large spike.
    pub fn read_with_delta(&mut self) -> anyhow::Result<PsiDelta> {
        let snapshot = self.read()?;
        let previous = self.prev_snapshot.as_ref();
        let step = |read_now: bool,
                    read_before: fn(&PsiSnapshot) -> bool,
                    now: u64,
                    before: fn(&PsiSnapshot) -> u64| {
            let prev = previous?;
            (read_now && read_before(prev)).then_some(())?;
            now.checked_sub(before(prev))
        };
        let mem_stall_delta_us = step(
            snapshot.mem_read,
            |p| p.mem_read,
            snapshot.mem_some_total_us,
            |p| p.mem_some_total_us,
        );
        let cpu_stall_delta_us = step(
            snapshot.cpu_read,
            |p| p.cpu_read,
            snapshot.cpu_some_total_us,
            |p| p.cpu_some_total_us,
        );
        let io_stall_delta_us = step(
            snapshot.io_read,
            |p| p.io_read,
            snapshot.io_some_total_us,
            |p| p.io_some_total_us,
        );
        let mem_stall_spike = mem_stall_delta_us.is_some_and(|d| d > MEM_STALL_SPIKE_THRESHOLD_US);

        let swapped_pages_delta = previous.and_then(|prev| {
            snapshot
                .swapped_pages_total?
                .checked_sub(prev.swapped_pages_total?)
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
        counter("pswpin")?.checked_add(counter("pswpout")?)
    }

    fn read_file(&self, rel_path: &str) -> anyhow::Result<PsiFile> {
        let content = fs::read_to_string(self.proc_root.join(rel_path))?;
        parse_pressure(&content)
            .ok_or_else(|| anyhow::anyhow!("malformed pressure file {rel_path}"))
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

#[derive(Default)]
struct PsiFile {
    some: Option<PsiLine>,
    full: Option<PsiLine>,
}

/// Parses a Linux pressure file. Every `some`/`full` line must carry a finite `avg10` in `[0, 100]` and an integer
/// `total`, and each kind may appear once; anything else makes the whole file unreadable rather than a measured zero.
fn parse_pressure(content: &str) -> Option<PsiFile> {
    let mut file = PsiFile::default();
    for line in content.lines().filter(|line| !line.trim().is_empty()) {
        let mut parts = line.split_whitespace();
        let kind = parts.next()?;
        let mut avg10 = None;
        let mut total = None;
        for part in parts {
            if let Some(value) = part.strip_prefix("avg10=") {
                let value: f64 = value.parse().ok()?;
                if !value.is_finite()
                    || !(0.0..=100.0).contains(&value)
                    || avg10.replace(value).is_some()
                {
                    return None;
                }
            } else if let Some(value) = part.strip_prefix("total=")
                && total.replace(value.parse::<u64>().ok()?).is_some()
            {
                return None;
            }
        }
        let slot = match kind {
            "some" => &mut file.some,
            "full" => &mut file.full,
            _ => continue,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(PsiLine {
            avg10: avg10?,
            total: total?,
        });
    }
    Some(file)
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

#[cfg(test)]
mod gap_tests {
    use super::*;

    fn root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("stutter-psi-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pressure")).unwrap();
        dir
    }

    fn write(dir: &std::path::Path, file: &str, body: &str) {
        fs::write(dir.join("pressure").join(file), body).unwrap();
    }

    fn line(kind: &str, total: u64) -> String {
        format!("{kind} avg10=0.00 avg60=0.00 avg300=0.00 total={total}\n")
    }

    #[test]
    fn a_gap_is_never_a_zero_followed_by_a_spike() {
        let dir = root("gap");
        write(&dir, "memory", &line("some", 500_000));
        let mut reader = PsiReader::with_root(dir.clone());
        assert_eq!(reader.read_with_delta().unwrap().mem_stall_delta_us, None);
        fs::remove_file(dir.join("pressure/memory")).unwrap();
        let gap = reader.read_with_delta().unwrap();
        assert_eq!(gap.mem_stall_delta_us, None);
        write(&dir, "memory", &line("some", 800_000));
        let back = reader.read_with_delta().unwrap();
        assert_eq!(back.mem_stall_delta_us, None);
        assert!(!back.mem_stall_spike);
        write(&dir, "memory", &line("some", 800_050));
        assert_eq!(
            reader.read_with_delta().unwrap().mem_stall_delta_us,
            Some(50)
        );
    }

    #[test]
    fn a_counter_reset_has_no_delta_and_a_true_zero_is_kept() {
        let dir = root("reset");
        write(&dir, "cpu", &line("some", 900));
        let mut reader = PsiReader::with_root(dir.clone());
        reader.read_with_delta().unwrap();
        write(&dir, "cpu", &line("some", 900));
        assert_eq!(
            reader.read_with_delta().unwrap().cpu_stall_delta_us,
            Some(0)
        );
        write(&dir, "cpu", &line("some", 10));
        assert_eq!(reader.read_with_delta().unwrap().cpu_stall_delta_us, None);
    }

    #[test]
    fn swap_counter_reset_and_missing_have_no_delta() {
        let dir = root("swap");
        fs::write(dir.join("vmstat"), "pswpin 10\npswpout 10\n").unwrap();
        let mut reader = PsiReader::with_root(dir.clone());
        reader.read_with_delta().unwrap();
        fs::write(dir.join("vmstat"), "pswpin 1\npswpout 1\n").unwrap();
        assert_eq!(reader.read_with_delta().unwrap().swapped_pages_delta, None);
        fs::remove_file(dir.join("vmstat")).unwrap();
        assert_eq!(reader.read_with_delta().unwrap().swapped_pages_delta, None);
    }

    #[test]
    fn malformed_pressure_files_are_unread_not_zero() {
        for body in [
            "some avg10=abc avg60=0 avg300=0 total=5\n".to_string(),
            "some avg10=NaN avg60=0 avg300=0 total=5\n".to_string(),
            "some avg10=inf avg60=0 avg300=0 total=5\n".to_string(),
            "some avg10=101.0 avg60=0 avg300=0 total=5\n".to_string(),
            "some avg60=0 avg300=0 total=5\n".to_string(),
            "some avg10=1.0 avg60=0 avg300=0\n".to_string(),
            "some avg10=1.0 avg60=0 avg300=0 total=-5\n".to_string(),
            format!("{}{}", line("some", 1), line("some", 2)),
            "some avg10=1.0 avg10=2.0 total=5\n".to_string(),
        ] {
            let dir = root("malformed");
            write(&dir, "memory", &body);
            let snapshot = PsiReader::with_root(dir).read().unwrap();
            assert!(!snapshot.mem_read, "{body:?}");
            assert_eq!(snapshot.mem_some_total_us, 0);
        }
    }

    #[test]
    fn a_missing_full_line_is_reported_absent_and_zero_stays_measured() {
        let dir = root("full");
        write(&dir, "memory", &line("some", 7));
        let snapshot = PsiReader::with_root(dir.clone()).read().unwrap();
        assert!(snapshot.mem_read && !snapshot.mem_full_read);
        write(
            &dir,
            "memory",
            &format!("{}{}", line("some", 7), line("full", 0)),
        );
        let snapshot = PsiReader::with_root(dir).read().unwrap();
        assert!(snapshot.mem_full_read);
        assert_eq!(snapshot.mem_full_total_us, 0);
    }
}
