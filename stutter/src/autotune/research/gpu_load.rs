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
    samples: Vec<Sample>,
    median: Option<u8>,
    power_mw: Option<u32>,
}

/// When, how busy, and the card's own power draw where its sensor gives one.
type Sample = (u128, u8, Option<u32>);

impl GpuLoad {
    pub fn clear(&mut self) {
        self.samples.clear();
        self.median = None;
        self.power_mw = None;
    }

    /// Reads `<sys>/class/drm/card*/device/gpu_busy_percent`; with two readable cards the game's is unknown.
    pub fn sample(&mut self, sys_root: &Path) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        if let (Ok(now), Some((busy, power))) = (now, read(sys_root)) {
            self.push((now.as_nanos(), busy, power));
        }
    }

    fn push(&mut self, sample: Sample) {
        if self.samples.len() < MAX_SAMPLES {
            self.samples.push(sample);
        }
    }

    /// The median over the benchmark's frames. `completed_unix_nanos` is when the game was first seen gone, which on
    /// this route follows the benchmark's end closely; a game that lingered would pull its menu into the window.
    pub fn settle(&mut self, completion: &CyberpunkBenchmarkCompletion) {
        let Some(context) = completion.context.as_ref() else {
            return;
        };
        let seconds = context.frame_count as f64 / completion.metrics.average_fps;
        let end = completion.completed_unix_nanos;
        self.median = self.window_median(end, seconds, |(_, busy, _)| Some(*busy));
        self.power_mw = self.window_median(end, seconds, |(_, _, power)| *power);
    }

    fn window_median<T: Ord + Copy>(
        &self,
        end: u128,
        seconds: f64,
        of: impl Fn(&Sample) -> Option<T>,
    ) -> Option<T> {
        let start = end.checked_sub((seconds * 1e9) as u128)?;
        let mut window: Vec<T> = self
            .samples
            .iter()
            .filter(|(at, ..)| (start..=end).contains(at))
            .filter_map(of)
            .collect();
        window.sort_unstable();
        (window.len() >= MIN_SAMPLES).then(|| window[window.len() / 2])
    }

    pub fn median(&self) -> Option<u8> {
        self.median
    }

    pub fn power_mw(&self) -> Option<u32> {
        self.power_mw
    }
}

/// The card's `power1_average` (or `power1_input`) under its hwmon directory, in milliwatts.
fn power(device: &Path) -> Option<u32> {
    let hwmon = std::fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .next()?;
    ["power1_average", "power1_input"].iter().find_map(|name| {
        let text = std::fs::read_to_string(hwmon.path().join(name)).ok()?;
        u32::try_from(text.trim().parse::<u64>().ok()? / 1000).ok()
    })
}

fn read(sys_root: &Path) -> Option<(u8, Option<u32>)> {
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
            let device = entry.path().join("device");
            let busy = std::fs::read_to_string(device.join("gpu_busy_percent")).ok()?;
            Some((busy, device))
        });
    let (only, device) = readings.next()?;
    if readings.next().is_some() {
        return None;
    }
    let busy = only.trim().parse().ok().filter(|busy| *busy <= 100)?;
    Some((busy, power(&device)))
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
            load.push((at * second, 5, Some(30_000)));
        }
        for at in 30..50 {
            load.push((at * second, 99, (at > 45).then_some(300_000)));
        }
        let busy = |end, seconds| load.window_median(end, seconds, |(_, busy, _)| Some(*busy));
        assert_eq!(busy(49 * second, 19.0), Some(99));
        assert_eq!(busy(49 * second, 49.0), Some(5));
        assert_eq!(busy(49 * second, 5.0), None);
        // Too few power readings in the window is no power figure, whatever the busy samples say.
        let power = |seconds| load.window_median(49 * second, seconds, |(_, _, power)| *power);
        assert_eq!(power(19.0), None);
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
        assert_eq!(read(sys.path()), Some((97, None)));
        let hwmon = sys.path().join("class/drm/card1/device/hwmon/hwmon3");
        std::fs::create_dir_all(&hwmon).expect("hwmon");
        std::fs::write(hwmon.join("power1_average"), "214000000\n").expect("power");
        assert_eq!(read(sys.path()), Some((97, Some(214_000))));
        card("card2", "5\n");
        assert_eq!(read(sys.path()), None);
    }
}
