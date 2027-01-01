//! PLAN.md 6.1: a scene's CPU- or GPU-bound label is provisional until the host measures it. The GPU's busy
//! share is sampled while the game runs and kept only for the benchmark's own window, so that loading screens
//! do not dilute it.
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{cyberpunk::CyberpunkBenchmarkCompletion, report::AttemptEvidenceV1};

/// At or above this median the GPU was the limit; below it something else was, which is not named here.
pub const SATURATED_PERCENT: u8 = 95;
const MIN_SAMPLES: usize = 10;
const MAX_SAMPLES: usize = 20_000;

#[derive(Debug, Default)]
pub struct GpuLoad {
    samples: Vec<(u128, u8)>,
    median: Option<u8>,
}

impl GpuLoad {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.median = None;
    }

    /// Reads `<sys>/class/drm/card*/device/gpu_busy_percent`; with two readable cards the game's is unknown.
    pub fn sample(&mut self, sys_root: &Path) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        if let (Ok(now), Some(busy)) = (now, read(sys_root)) {
            self.push(now.as_nanos(), busy);
        }
    }

    fn push(&mut self, unix_nanos: u128, busy: u8) {
        if self.samples.len() < MAX_SAMPLES {
            self.samples.push((unix_nanos, busy));
        }
    }

    /// The median over the benchmark's frames. `completed_unix_nanos` is when the game was first seen gone, which on
    /// this route follows the benchmark's end closely; a game that lingered would pull its menu into the window.
    pub fn settle(&mut self, completion: &CyberpunkBenchmarkCompletion) {
        self.median = completion.context.as_ref().and_then(|context| {
            let seconds = context.frame_count as f64 / completion.metrics.average_fps;
            self.window_median(completion.completed_unix_nanos, seconds)
        });
    }

    fn window_median(&self, end: u128, seconds: f64) -> Option<u8> {
        let start = end.checked_sub((seconds * 1e9) as u128)?;
        let mut window: Vec<u8> = self
            .samples
            .iter()
            .filter(|(at, _)| (start..=end).contains(at))
            .map(|(_, busy)| *busy)
            .collect();
        window.sort_unstable();
        (window.len() >= MIN_SAMPLES).then(|| window[window.len() / 2])
    }

    pub fn median(&self) -> Option<u8> {
        self.median
    }
}

fn read(sys_root: &Path) -> Option<u8> {
    let mut readings = std::fs::read_dir(sys_root.join("class/drm"))
        .ok()?
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.strip_prefix("card")
                .is_some_and(|rest| rest.bytes().all(|byte| byte.is_ascii_digit()))
        })
        .filter_map(|entry| {
            std::fs::read_to_string(entry.path().join("device/gpu_busy_percent")).ok()
        });
    let only = readings.next()?;
    if readings.next().is_some() {
        return None;
    }
    only.trim().parse().ok().filter(|busy| *busy <= 100)
}

/// What the study's attempts measured of the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuLoadSummary {
    /// The median of the attempts' medians.
    pub median_busy_percent: u8,
    pub attempts_measured: u32,
    pub gpu_saturated: bool,
}

/// `None` when no attempt measured it: unmeasured is not "not saturated".
pub fn summarize<'a>(
    evidence: impl IntoIterator<Item = &'a AttemptEvidenceV1>,
) -> Option<GpuLoadSummary> {
    let mut medians: Vec<u8> = evidence
        .into_iter()
        .filter_map(|item| item.thermal?.end.gpu_busy_percent)
        .collect();
    medians.sort_unstable();
    let median = *medians.get(medians.len() / 2)?;
    Some(GpuLoadSummary {
        median_busy_percent: median,
        attempts_measured: u32::try_from(medians.len()).unwrap_or(u32::MAX),
        gpu_saturated: median >= SATURATED_PERCENT,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_benchmarks_window_counts_and_too_few_samples_measure_nothing() {
        let second = 1_000_000_000u128;
        let mut load = GpuLoad::default();
        for at in 0..30 {
            load.push(at * second, 5);
        }
        for at in 30..50 {
            load.push(at * second, 99);
        }
        assert_eq!(load.window_median(49 * second, 19.0), Some(99));
        assert_eq!(load.window_median(49 * second, 49.0), Some(5));
        assert_eq!(load.window_median(49 * second, 5.0), None);
    }

    #[test]
    fn one_cards_reading_is_taken_and_two_are_ambiguous() {
        let sys = tempfile::tempdir().expect("sys");
        let card = |name: &str, text: &str| {
            let device = sys.path().join("class/drm").join(name).join("device");
            std::fs::create_dir_all(&device).expect("device");
            std::fs::write(device.join("gpu_busy_percent"), text).expect("busy");
        };
        assert_eq!(read(sys.path()), None);
        card("card1", "97\n");
        card("card1-DP-1", "3\n");
        assert_eq!(read(sys.path()), Some(97));
        card("card2", "5\n");
        assert_eq!(read(sys.path()), None);
    }
}
