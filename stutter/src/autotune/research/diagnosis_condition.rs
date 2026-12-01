//! Whether a case's matched attempts really differed as the case says, measured from their own raw windows and never
//! from what the campaign started. A load that ran is exposure; the truth stands only when the measured populations show
//! it. Every rule is one the product already holds elsewhere: runnable pressure is the direct-signal trigger (p99 of at
//! least 2 ms over at least the sample floor), GPU saturation the case's median busy share, I/O contention the
//! block-I/O overlap count. A population too small or lossy to judge leaves the case unscorable.

use serde::{Deserialize, Serialize};

use super::{CaseSetup, CaseWindow, DiagnosisCase, GuardEvent, median_gpu_busy};
use crate::autotune::{
    objective::{MINIMUM_RUNNABLE_SAMPLES, ObjectiveSignals},
    situation_model::SCHEDULER_PRESSURE_P99_NS,
};

/// What one attempt's window measured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Measured {
    pub started_unix: u64,
    pub ended_unix: u64,
    pub runnable_events: u64,
    /// Absent when the population gives no percentile.
    pub runnable_p99_ns: Option<u64>,
    pub gpu_busy_median_percent: Option<u32>,
    pub block_io_overlaps: u64,
    /// Nothing was dropped or cut from the window.
    pub complete: bool,
}

impl Measured {
    pub(crate) fn of(window: &CaseWindow<'_>) -> Self {
        let mut signals = ObjectiveSignals::default();
        signals.set_runnable_latency_from_histogram(window.histogram, window.max_ns);
        Self {
            started_unix: window.started_unix,
            ended_unix: window.ended_unix,
            runnable_events: window.histogram.iter().map(|bucket| bucket.count).sum(),
            runnable_p99_ns: signals.runnable_latency_p99_ns,
            gpu_busy_median_percent: median_gpu_busy(window.events),
            block_io_overlaps: window
                .events
                .iter()
                .filter(|event| {
                    matches!(event, GuardEvent::BlockIo { event, .. } if event.duration_ns > 0)
                })
                .count() as u64,
            complete: window.lost_events == 0 && !window.truncated,
        }
    }

    /// Whether the game was under runnable pressure; `None` when the window cannot say.
    fn pressured(&self) -> Option<bool> {
        if !self.complete || self.runnable_events < MINIMUM_RUNNABLE_SAMPLES {
            return None;
        }
        self.runnable_p99_ns
            .map(|p99| p99 >= SCHEDULER_PRESSURE_P99_NS)
    }
}

/// The least median GPU busy share at which the GPU counts as saturated.
const SATURATED_BUSY_PERCENT: u32 = 95;

/// Whether the untreated (`off`) and treated (`on`) attempts show the case's truth.
pub(crate) fn contrast(
    case: DiagnosisCase,
    setup: &CaseSetup,
    off: &Measured,
    on: &Measured,
) -> Result<(), &'static str> {
    let known = |measured: &Measured| measured.pressured().ok_or("DiagnosisPressureUnknown");
    match case {
        // A negative needs both attempts measured quiet, not merely nothing started.
        DiagnosisCase::CleanIdle => {
            if known(off)? || known(on)? {
                return Err("DiagnosisNotQuiet");
            }
            Ok(())
        }
        // One causal family: the load made the game wait where it did not wait before.
        DiagnosisCase::Contention | DiagnosisCase::Compile => {
            if known(off)? || !known(on)? {
                return Err("DiagnosisNoRunnableContrast");
            }
            Ok(())
        }
        DiagnosisCase::Separated => {
            if known(on)? {
                return Err("DiagnosisNotQuiet");
            }
            Ok(())
        }
        // The GPU is the limit and the CPU side is shown not to be, so a CPU cause can be graded false.
        DiagnosisCase::GpuSaturated => {
            if on
                .gpu_busy_median_percent
                .is_none_or(|busy| busy < SATURATED_BUSY_PERCENT)
            {
                return Err("DiagnosisGpuNotSaturated");
            }
            if known(on)? {
                return Err("DiagnosisRunnablePressureBesideTheGpu");
            }
            Ok(())
        }
        // The writer shares the game's device, and the game's I/O overlaps appear only beside it.
        DiagnosisCase::BlockIo => {
            if setup.shared_device != Some(true) {
                return Err("DiagnosisIoDeviceNotShared");
            }
            known(off)?;
            known(on)?;
            if off.block_io_overlaps != 0 || on.block_io_overlaps == 0 {
                return Err("DiagnosisNoIoContrast");
            }
            Ok(())
        }
    }
}
