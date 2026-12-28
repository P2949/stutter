mod model;
mod score;
mod signals;
mod utils;

use std::{
    collections::{BTreeMap, VecDeque},
    time::Duration,
};

pub use model::RollingWindowScore;
use utils::*;

use crate::{
    autotune::{
        cpu_throttle::Counter, objective::ObjectiveSignals, quality::OnlineDataQualityPolicy,
    },
    diagnosis::LiveDiagnosisEntry,
    recorder::{
        BlockIoRecord, CpuFreqRecord, ForegroundEvent, FrameEvent, GpuSample, IntervalRecord,
        IrqEventRecord,
    },
};

#[derive(Debug, Clone)]
pub struct RollingWindow {
    duration: Duration,
    intervals: VecDeque<IntervalRecord>,
    /// Each interval's loss as `(elapsed_ms, lost)`, kept apart from the task records: an interval with no target
    /// record still lost what it lost.
    interval_losses: VecDeque<(u64, u64)>,
    /// The CPU's cumulative throttle counter as `(elapsed_ms, reading)`; a failed read is kept as `None`, so it cannot
    /// be skipped over.
    cpu_throttle: VecDeque<(u64, Option<Counter>)>,
    /// The CPU's cumulative power-limit counter, likewise, where the kernel exposes one.
    cpu_power_limit: VecDeque<(u64, Option<Counter>)>,
    /// The owner's election that no new power-limit notification counts as "not limited".
    accept_no_power_limit_notice: bool,
    frames: VecDeque<FrameEvent>,
    diagnoses: VecDeque<LiveDiagnosisEntry>,
    irq_events: VecDeque<IrqEventRecord>,
    block_io_events: VecDeque<BlockIoRecord>,
    gpu_samples: VecDeque<GpuSample>,
    cpu_freq_events: VecDeque<CpuFreqRecord>,
    foreground_events: VecDeque<ForegroundEvent>,
    workload_progress: VecDeque<crate::workload_progress::WorkloadProgressRecord>,
    dropped_invalid_frames: u64,
    frame_stream: Option<crate::telemetry::quality::StreamQuality>,
    /// The newest instant this window has been read at since it was last cleared. It is kept apart from what is
    /// retained, so that forward pruning cannot let a late row revive a window that has already passed.
    high_water_ms: u64,
}

impl RollingWindow {
    pub fn new(duration: Duration) -> Self {
        Self {
            duration,
            intervals: VecDeque::new(),
            interval_losses: VecDeque::new(),
            cpu_throttle: VecDeque::new(),
            cpu_power_limit: VecDeque::new(),
            accept_no_power_limit_notice: false,
            frames: VecDeque::new(),
            diagnoses: VecDeque::new(),
            irq_events: VecDeque::new(),
            block_io_events: VecDeque::new(),
            gpu_samples: VecDeque::new(),
            cpu_freq_events: VecDeque::new(),
            foreground_events: VecDeque::new(),
            workload_progress: VecDeque::new(),
            dropped_invalid_frames: 0,
            frame_stream: None,
            high_water_ms: 0,
        }
    }

    /// Records the verified provenance and health of the stream feeding `frames()`. Without it
    /// the frames are unattributed and can never be a direct frame-primary signal.
    pub fn attest_frame_stream(&mut self, quality: crate::telemetry::quality::StreamQuality) {
        self.frame_stream = Some(quality);
    }

    pub fn frame_stream(&self) -> Option<&crate::telemetry::quality::StreamQuality> {
        self.frame_stream.as_ref()
    }

    pub fn intervals(&self) -> &VecDeque<IntervalRecord> {
        &self.intervals
    }
    pub fn frames(&self) -> &VecDeque<FrameEvent> {
        &self.frames
    }
    pub fn diagnoses(&self) -> &VecDeque<LiveDiagnosisEntry> {
        &self.diagnoses
    }
    pub fn irq_events(&self) -> &VecDeque<IrqEventRecord> {
        &self.irq_events
    }
    pub fn block_io_events(&self) -> &VecDeque<BlockIoRecord> {
        &self.block_io_events
    }
    pub fn gpu_samples(&self) -> &VecDeque<GpuSample> {
        &self.gpu_samples
    }
    pub fn cpu_freq_events(&self) -> &VecDeque<CpuFreqRecord> {
        &self.cpu_freq_events
    }
    pub fn foreground_events(&self) -> &VecDeque<ForegroundEvent> {
        &self.foreground_events
    }
    pub fn workload_progress(&self) -> &VecDeque<crate::workload_progress::WorkloadProgressRecord> {
        &self.workload_progress
    }

    /// Account one interval's loss, whether or not it carried any task record.
    pub fn push_interval_loss(&mut self, elapsed_ms: u64, lost: u64) {
        if lost > 0 {
            push_sorted_by_elapsed(&mut self.interval_losses, (elapsed_ms, lost), |loss| loss.0);
        }
        self.prune_to(
            self.latest_elapsed_ms()
                .unwrap_or(elapsed_ms)
                .max(elapsed_ms),
        );
    }

    pub(crate) fn push_cpu_throttle(&mut self, elapsed_ms: u64, reading: Option<Counter>) {
        push_sorted_by_elapsed(&mut self.cpu_throttle, (elapsed_ms, reading), |reading| {
            reading.0
        });
        self.prune_to(
            self.latest_elapsed_ms()
                .unwrap_or(elapsed_ms)
                .max(elapsed_ms),
        );
    }

    pub(crate) fn push_cpu_power_limit(&mut self, elapsed_ms: u64, reading: Option<Counter>) {
        push_sorted_by_elapsed(
            &mut self.cpu_power_limit,
            (elapsed_ms, reading),
            |reading| reading.0,
        );
        self.prune_to(
            self.latest_elapsed_ms()
                .unwrap_or(elapsed_ms)
                .max(elapsed_ms),
        );
    }

    /// Throttle events inside the window.
    pub(crate) fn cpu_throttle_events(&self) -> Option<u64> {
        counter_rise(&self.cpu_throttle)
    }

    pub(crate) fn accept_no_power_limit_notice(&mut self, accept: bool) {
        self.accept_no_power_limit_notice = accept;
    }

    pub(crate) fn no_notice_accepted(&self) -> bool {
        self.accept_no_power_limit_notice
    }

    /// Power-limit notifications inside the window.
    pub(crate) fn cpu_power_limit_events(&self) -> Option<u64> {
        counter_rise(&self.cpu_power_limit)
    }

    pub(crate) fn interval_losses(&self) -> &VecDeque<(u64, u64)> {
        &self.interval_losses
    }

    pub fn push_workload_progress(
        &mut self,
        record: crate::workload_progress::WorkloadProgressRecord,
    ) {
        let elapsed_ms = record.elapsed_ms;
        push_sorted_by_elapsed(&mut self.workload_progress, record, |record| {
            record.elapsed_ms
        });
        self.prune_to(
            self.latest_elapsed_ms()
                .unwrap_or(elapsed_ms)
                .max(elapsed_ms),
        );
    }

    pub fn duration(&self) -> Duration {
        self.duration
    }

    pub fn duration_ms(&self) -> u64 {
        self.duration.as_millis().min(u128::from(u64::MAX)) as u64
    }

    pub fn is_empty(&self) -> bool {
        self.intervals.is_empty()
            && self.frames.is_empty()
            && self.diagnoses.is_empty()
            && self.irq_events.is_empty()
            && self.block_io_events.is_empty()
            && self.gpu_samples.is_empty()
            && self.cpu_freq_events.is_empty()
            && self.foreground_events.is_empty()
            && self.workload_progress.is_empty()
            && self.interval_losses.is_empty()
            && self.cpu_throttle.is_empty()
            && self.cpu_power_limit.is_empty()
    }

    /// Drops the frames and the stream attestation, for a source that ended or began a new epoch.
    pub fn clear_frames(&mut self) {
        self.frames.clear();
        self.frame_stream = None;
    }

    pub fn clear(&mut self) {
        self.intervals.clear();
        self.interval_losses.clear();
        self.frames.clear();
        self.diagnoses.clear();
        self.irq_events.clear();
        self.block_io_events.clear();
        self.gpu_samples.clear();
        self.cpu_freq_events.clear();
        self.foreground_events.clear();
        self.workload_progress.clear();
        self.cpu_throttle.clear();
        self.cpu_power_limit.clear();
        self.high_water_ms = 0;
        self.dropped_invalid_frames = 0;
        // Trust belongs to the data it described: a cleared window attests nothing.
        self.frame_stream = None;
    }

    pub fn latest_elapsed_ms(&self) -> Option<u64> {
        [
            self.intervals.back().map(|record| record.elapsed_ms),
            self.frames.back().map(|frame| frame.elapsed_ms),
            self.diagnoses.back().map(|diagnosis| diagnosis.elapsed_ms),
            self.irq_events.back().and_then(|event| event.elapsed_ms),
            self.block_io_events.back().map(|event| event.elapsed_ms),
            self.gpu_samples.back().map(|sample| sample.elapsed_ms),
            self.cpu_freq_events.back().map(|event| event.elapsed_ms),
            self.foreground_events.back().map(|event| event.elapsed_ms),
            self.workload_progress
                .back()
                .map(|record| record.elapsed_ms),
            self.interval_losses.back().map(|loss| loss.0),
            self.cpu_throttle.back().map(|reading| reading.0),
            self.cpu_power_limit.back().map(|reading| reading.0),
        ]
        .into_iter()
        .flatten()
        .max()
    }

    pub fn window_start_ms_for(&self, now_elapsed_ms: u64) -> u64 {
        now_elapsed_ms.saturating_sub(self.duration_ms())
    }

    pub fn push_interval(&mut self, record: IntervalRecord) {
        let elapsed_ms = record.elapsed_ms;
        push_sorted_by_elapsed(&mut self.intervals, record, |record| record.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_intervals<I>(&mut self, records: I)
    where
        I: IntoIterator<Item = IntervalRecord>,
    {
        let mut records = records.into_iter().collect::<Vec<_>>();
        if records.is_empty() {
            return;
        }

        records.sort_by_key(|record| record.elapsed_ms);
        self.intervals.extend(records);
        sort_intervals_by_elapsed(&mut self.intervals);
        // invariant: self.intervals is non-empty because the empty batch returned above.
        let latest_elapsed_ms = self.intervals[self.intervals.len() - 1].elapsed_ms;
        self.prune_to(latest_elapsed_ms);
    }

    pub fn push_frame(&mut self, frame: FrameEvent) {
        let elapsed_ms = frame.elapsed_ms;
        if !is_valid_frametime_ms(frame.frametime_ms) {
            self.dropped_invalid_frames = self.dropped_invalid_frames.saturating_add(1);
            self.prune_to(elapsed_ms);
            return;
        }

        push_sorted_by_elapsed(&mut self.frames, frame, |frame| frame.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_irq_event(&mut self, mut event: IrqEventRecord) {
        let Some(elapsed_ms) = event.elapsed_ms.or_else(|| self.latest_elapsed_ms()) else {
            return;
        };
        event.elapsed_ms = Some(elapsed_ms);
        push_sorted_by_elapsed(&mut self.irq_events, event, |event| {
            event.elapsed_ms.unwrap_or(0)
        });
        self.prune_to(elapsed_ms);
    }

    pub fn push_block_io_event(&mut self, event: BlockIoRecord) {
        let elapsed_ms = event.elapsed_ms;
        push_sorted_by_elapsed(&mut self.block_io_events, event, |event| event.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_gpu_sample(&mut self, sample: GpuSample) {
        let elapsed_ms = sample.elapsed_ms;
        push_sorted_by_elapsed(&mut self.gpu_samples, sample, |sample| sample.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_cpu_freq_event(&mut self, event: CpuFreqRecord) {
        let elapsed_ms = event.elapsed_ms;
        push_sorted_by_elapsed(&mut self.cpu_freq_events, event, |event| event.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_foreground_event(&mut self, event: ForegroundEvent) {
        let elapsed_ms = event.elapsed_ms;
        push_sorted_by_elapsed(&mut self.foreground_events, event, |event| event.elapsed_ms);
        self.prune_to(elapsed_ms);
    }

    pub fn push_diagnosis(&mut self, diagnosis: LiveDiagnosisEntry) {
        let elapsed_ms = diagnosis.elapsed_ms;
        push_sorted_by_elapsed(&mut self.diagnoses, diagnosis, |diagnosis| {
            diagnosis.elapsed_ms
        });
        self.prune_to(elapsed_ms);
    }

    /// Drop what is older than the window ending at `now_elapsed_ms`. The window never moves back: it ends at the newest
    /// observation held, so a late arrival is dropped with the rest of what that window has passed.
    pub fn prune_to(&mut self, now_elapsed_ms: u64) {
        let now_elapsed_ms = now_elapsed_ms
            .max(self.latest_elapsed_ms().unwrap_or(0))
            .max(self.high_water_ms);
        self.high_water_ms = now_elapsed_ms;
        let start_ms = self.window_start_ms_for(now_elapsed_ms);

        drain_front_before_elapsed(&mut self.intervals, start_ms, |record| record.elapsed_ms);
        drain_front_before_elapsed(&mut self.interval_losses, start_ms, |loss| loss.0);
        drain_front_before_elapsed(&mut self.cpu_throttle, start_ms, |reading| reading.0);
        drain_front_before_elapsed(&mut self.cpu_power_limit, start_ms, |reading| reading.0);
        drain_front_before_elapsed(&mut self.frames, start_ms, |frame| frame.elapsed_ms);
        drain_front_before_elapsed(&mut self.diagnoses, start_ms, |diagnosis| {
            diagnosis.elapsed_ms
        });
        drain_front_before_elapsed(&mut self.irq_events, start_ms, |event| {
            event.elapsed_ms.unwrap_or(0)
        });
        drain_front_before_elapsed(&mut self.block_io_events, start_ms, |event| {
            event.elapsed_ms
        });
        drain_front_before_elapsed(&mut self.gpu_samples, start_ms, |sample| sample.elapsed_ms);
        drain_front_before_elapsed(&mut self.cpu_freq_events, start_ms, |event| {
            event.elapsed_ms
        });
        drain_front_before_elapsed(&mut self.foreground_events, start_ms, |event| {
            event.elapsed_ms
        });
        drain_front_before_elapsed(&mut self.workload_progress, start_ms, |record| {
            record.elapsed_ms
        });
    }

    pub fn retain_latest_window(&mut self) {
        if let Some(now_elapsed_ms) = self.latest_elapsed_ms() {
            self.prune_to(now_elapsed_ms);
        }
    }

    pub fn interval_count(&self) -> usize {
        self.intervals.len()
    }

    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    pub fn dropped_invalid_frame_count(&self) -> u64 {
        self.dropped_invalid_frames
    }

    pub fn diagnosis_count(&self) -> usize {
        self.diagnoses.len()
    }

    pub fn total_event_count(&self) -> usize {
        self.interval_count()
            .saturating_add(self.frame_count())
            .saturating_add(self.diagnosis_count())
            .saturating_add(self.irq_events.len())
            .saturating_add(self.block_io_events.len())
            .saturating_add(self.gpu_samples.len())
            .saturating_add(self.cpu_freq_events.len())
            .saturating_add(self.foreground_events.len())
            .saturating_add(self.workload_progress.len())
    }

    pub fn frame_p99_ms(&self) -> f64 {
        percentile_f64(
            self.frames
                .iter()
                .map(|frame| frame.frametime_ms)
                .filter(|value| is_valid_frametime_ms(*value))
                .collect(),
            0.99,
        )
        .unwrap_or(0.0)
    }

    /// How many valid frames took longer than each threshold.
    pub fn frames_over_ms(&self, thresholds: [f64; 3]) -> [u64; 3] {
        thresholds.map(|threshold| {
            self.frames
                .iter()
                .filter(|frame| is_valid_frametime_ms(frame.frametime_ms))
                .filter(|frame| frame.frametime_ms > threshold)
                .count() as u64
        })
    }

    pub fn frame_max_ms(&self) -> f64 {
        self.frames
            .iter()
            .map(|frame| frame.frametime_ms)
            .filter(|value| is_valid_frametime_ms(*value))
            .fold(0.0, f64::max)
    }

    pub fn scored_samples(&self) -> u64 {
        self.intervals
            .iter()
            .map(|record| record.samples)
            .fold(0_u64, u64::saturating_add)
    }

    pub fn recent_diagnoses_vec(&self) -> Vec<LiveDiagnosisEntry> {
        self.diagnoses.iter().cloned().collect()
    }

    pub fn objective_signals(&self) -> ObjectiveSignals {
        signals::compute_objective_signals(self, None, None)
    }

    /// The signals of a window read for a target known only by pid: its runnable-latency population is empty, as no
    /// record can then be shown to belong to that process and not to an earlier holder of the pid.
    pub(crate) fn objective_signals_for_target(
        &self,
        root_pid: u32,
        member_pids: &std::collections::BTreeSet<u32>,
    ) -> ObjectiveSignals {
        let _ = member_pids;
        signals::compute_objective_signals(self, Some((root_pid, &BTreeMap::new())), None)
    }

    /// The signals for one identified process: `root_start_ticks` is the start time of `root_pid`.
    pub(crate) fn objective_signals_for_identified_target(
        &self,
        root_pid: u32,
        root_start_ticks: Option<u64>,
        member_pids: &BTreeMap<u32, u64>,
    ) -> ObjectiveSignals {
        signals::compute_objective_signals(self, Some((root_pid, member_pids)), root_start_ticks)
    }

    pub fn score(&self) -> RollingWindowScore {
        self.score_with_quality_policy(&OnlineDataQualityPolicy::default())
    }

    pub(crate) fn score_with_quality_policy(
        &self,
        quality_policy: &OnlineDataQualityPolicy,
    ) -> RollingWindowScore {
        score::compute_rolling_window_score(self, quality_policy)
    }

    /// Events the monitor lost while this window was being filled.
    pub fn drop_total(&self) -> u64 {
        score::window_drop_total(self)
    }
}

impl Default for RollingWindow {
    fn default() -> Self {
        Self::new(Duration::from_secs(30))
    }
}

#[cfg(test)]
mod tests;

/// How far a cumulative counter rose: two or more readings, every one of them made, over the same files and never
/// stepping back, or nothing.
fn counter_rise(readings: &VecDeque<(u64, Option<Counter>)>) -> Option<u64> {
    let (first, last) = (readings.front()?.1?, readings.back()?.1?);
    let ordered = readings.iter().zip(readings.iter().skip(1)).all(|(a, b)| {
        matches!((a.1, b.1), (Some(a), Some(b)) if a.coverage == b.coverage && a.total <= b.total)
    });
    (readings.len() >= 2 && ordered).then(|| last.total - first.total)
}
