//! eBPF loader handle and report model types.

use aya::{
    Ebpf,
    maps::{HashMap as AyaHashMap, MapData, PerCpuArray, RingBuf},
};
use serde::{Deserialize, Serialize};
use stutter_common::{
    DROP_BLOCK_FALLBACK_KEY_COLLISION, DROP_BLOCK_START_INSERT_FAILED,
    DROP_BLOCK_SUBMITTER_AMBIGUOUS, DROP_BLOCK_ZERO_KEY, DROP_CPU_ACCOUNTING_UNTRACKED,
    DROP_DRM_FENCE_AMBIGUOUS_WAITER, DROP_DRM_FENCE_INSERT_FAILED, DROP_DRM_FENCE_MISSING_START,
    DROP_IRQ_START_TIMES_INSERT_FAILED, DROP_KMS_FLIP_START_INSERT_FAILED,
    DROP_PROCESS_LIFECYCLE_INSERT_FAILED, DROP_RINGBUF_RESERVE_FAILED,
    DROP_WAKEUP_DATA_CONSUMED_READ_FAILED, DROP_WAKEUP_DATA_INSERT_FAILED,
    DROP_WAKEUP_DATA_REPLACED_ENTRY, DROP_WAKEUP_DATA_STALE_ENTRY,
};
use tokio::io::unix::AsyncFd;

use crate::probe_activation::ProbeActivationPlan;

pub struct LoadedEbpf {
    pub(crate) _ebpf: Ebpf,
    pub events: AsyncFd<RingBuf<MapData>>,
    pub target_pid_map: AyaHashMap<MapData, u32, u8>,
    pub target_irq_map: Option<AyaHashMap<MapData, u32, u8>>,
    // Stored to keep the optional native cgroup map FD alive for the session.
    pub target_cgroup_map: Option<AyaHashMap<MapData, u64, u8>>,
    pub prev_faults_map: Option<AyaHashMap<MapData, u32, [u64; 2]>>, // (tid) -> (maj, min)
    pub block_io_correlation_basis: BlockIoCorrelationBasis,
    pub native_cgroup_filter: NativeCgroupFilterStatus,
    pub activation_plan: ProbeActivationPlan,
    pub(crate) drop_counters: PerCpuArray<MapData, u64>,
    /// Distinguishes this load of the programs from any other in the process (starts at 1).
    pub(crate) load_generation: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeCgroupFilterStatus {
    /// The user requested native cgroup filtering for this run.
    pub enabled: bool,
    /// The eBPF cgroup-id filter was actually populated and active.
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub resolver: Option<String>,
    #[serde(default)]
    pub cgroup_path: Option<String>,
    #[serde(default)]
    pub cgroup_id: Option<u64>,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub warning: Option<String>,
}

impl NativeCgroupFilterStatus {
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn is_disabled(&self) -> bool {
        !self.enabled
            && !self.active
            && self.resolver.is_none()
            && self.cgroup_path.is_none()
            && self.cgroup_id.is_none()
            && !self.verified
            && self.warning.is_none()
    }

    pub fn unverified_directory_inode(cgroup_path: String, cgroup_id: u64) -> Self {
        Self {
            enabled: true,
            active: false,
            resolver: Some("directory_inode".to_owned()),
            cgroup_path: Some(cgroup_path),
            cgroup_id: Some(cgroup_id),
            verified: false,
            warning: Some(
                "native cgroup filtering was requested but not activated because directory-inode cgroup id resolution is not runtime-verified; PID expansion remains the authoritative scheduler-wakeup targeting path"
                    .to_owned(),
            ),
        }
    }

    pub fn verified_directory_inode(cgroup_path: String, cgroup_id: u64) -> Self {
        Self {
            enabled: true,
            active: true,
            resolver: Some("directory_inode".to_owned()),
            cgroup_path: Some(cgroup_path),
            cgroup_id: Some(cgroup_id),
            verified: true,
            warning: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockIoCorrelationBasis {
    Disabled,
    DevSector,
    RequestPointer,
}

impl BlockIoCorrelationBasis {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Disabled => "unavailable",
            Self::DevSector => "dev+sector",
            Self::RequestPointer => "request-pointer",
        }
    }

    pub fn confidence(self) -> &'static str {
        match self {
            Self::RequestPointer => "high",
            Self::DevSector => "medium",
            Self::Disabled => "none",
        }
    }

    pub fn warning(self) -> Option<&'static str> {
        match self {
            Self::RequestPointer => None,
            Self::DevSector => Some(
                "Block I/O correlation is approximate (dev+sector fallback); concurrent same-sector requests may collide. Ambiguous fallback samples are dropped, so block I/O latency coverage may be incomplete.",
            ),
            Self::Disabled => Some(
                "Block I/O correlation is unavailable because block_rq tracepoints were not requested, unavailable, or incompatible on this kernel.",
            ),
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "request-pointer" => Self::RequestPointer,
            "unavailable" | "not_requested" => Self::Disabled,
            _ => Self::DevSector,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DropCountersSnapshot {
    /// Which load of the BPF programs these cumulative counters belong to; a different value than the previous
    /// snapshot means the counters restarted at zero (zero for a snapshot that predates the field).
    #[serde(default, skip_serializing_if = "is_zero_generation")]
    pub load_generation: u64,
    /// Kernel counters this snapshot could not read. What they lost is unknown, so each counts as a loss.
    #[serde(default, skip_serializing_if = "is_zero_generation")]
    pub unreadable_counters: u64,
    #[serde(
        rename = "lost_wakeup_timestamp_inserts",
        alias = "wakeup_data_insert_failed"
    )]
    pub wakeup_data_insert_failed: u64,
    #[serde(default)]
    pub wakeup_data_stale_entries: u64,
    #[serde(default)]
    pub wakeup_data_replaced_entries: u64,
    #[serde(default)]
    pub wakeup_data_consumed_read_failed: u64,
    pub ringbuf_reserve_failed: u64,
    #[serde(default)]
    pub irq_start_times_insert_failed: u64,
    #[serde(default)]
    pub block_start_insert_failed: u64,
    #[serde(default)]
    pub block_fallback_key_collisions: u64,
    #[serde(default)]
    pub cpu_accounting_untracked: u64,
    #[serde(default)]
    pub block_zero_keys: u64,
    #[serde(default)]
    pub drm_fence_missing_start: u64,
    /// A KMS page-flip start could not be recorded, so that flip has no duration.
    #[serde(default)]
    pub kms_flip_start_insert_failed: u64,
    /// A DRM fence wait start, waiter count or signal time could not be recorded.
    #[serde(default)]
    pub drm_fence_insert_failed: u64,
    /// A per-task fault counter could not be recorded.
    #[serde(default)]
    pub process_lifecycle_insert_failed: u64,
    /// A fence wait could not be paired with its waiter exactly (a replaced start, or a done with no waiter count).
    #[serde(default)]
    pub drm_fence_ambiguous_waiter: u64,
    #[serde(default)]
    pub block_submitter_ambiguous: u64,
    /// Not a kernel counter: how many interval samples the monitor could not hand to this consumer, cumulative since the
    /// monitor started. The event bus stamps it per subscriber, so a lost interval is accounted like any other loss.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub consumer_lost_intervals: u64,
    /// The same for presented frames the consumer's queue had no room for.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub consumer_lost_frames: u64,
    /// Every other event the consumer's queue had no room for (IRQ, block I/O, GPU, frequency and the rest), so an
    /// objective built on them cannot read their absence as fewer of them.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub consumer_lost_events: u64,
    /// Not a kernel counter: rows of the frame log, or records of a presentation or buffer log, that were rejected,
    /// too long or never read, so what they said is missing from the evidence (PLAN T-03).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub frame_rows_lost: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl DropCountersSnapshot {
    /// Losses that take measurements out of a score, so that the run looks better than it was. Stale or
    /// replaced wakeup records are ordinary coalescing and are not counted.
    pub fn lost_scored_evidence(&self) -> u64 {
        self.wakeup_data_insert_failed
            .saturating_add(self.wakeup_data_consumed_read_failed)
            .saturating_add(self.ringbuf_reserve_failed)
            .saturating_add(self.unreadable_counters)
            .saturating_add(self.consumer_lost_frames)
            .saturating_add(self.consumer_lost_events)
            .saturating_add(self.frame_rows_lost)
    }

    pub fn total(&self) -> u64 {
        self.wakeup_data_insert_failed
            .saturating_add(self.unreadable_counters)
            .saturating_add(self.wakeup_data_stale_entries)
            .saturating_add(self.wakeup_data_replaced_entries)
            .saturating_add(self.wakeup_data_consumed_read_failed)
            .saturating_add(self.ringbuf_reserve_failed)
            .saturating_add(self.irq_start_times_insert_failed)
            .saturating_add(self.block_start_insert_failed)
            .saturating_add(self.block_fallback_key_collisions)
            .saturating_add(self.cpu_accounting_untracked)
            .saturating_add(self.block_zero_keys)
            .saturating_add(self.drm_fence_missing_start)
            .saturating_add(self.kms_flip_start_insert_failed)
            .saturating_add(self.drm_fence_insert_failed)
            .saturating_add(self.process_lifecycle_insert_failed)
            .saturating_add(self.drm_fence_ambiguous_waiter)
            .saturating_add(self.block_submitter_ambiguous)
            .saturating_add(self.consumer_lost_intervals)
            .saturating_add(self.consumer_lost_frames)
            .saturating_add(self.consumer_lost_events)
            .saturating_add(self.frame_rows_lost)
    }

    pub fn total_excluding_block_io(&self) -> u64 {
        self.wakeup_data_insert_failed
            .saturating_add(self.unreadable_counters)
            .saturating_add(self.wakeup_data_stale_entries)
            .saturating_add(self.wakeup_data_replaced_entries)
            .saturating_add(self.wakeup_data_consumed_read_failed)
            .saturating_add(self.ringbuf_reserve_failed)
            .saturating_add(self.irq_start_times_insert_failed)
            .saturating_add(self.cpu_accounting_untracked)
            .saturating_add(self.drm_fence_missing_start)
            .saturating_add(self.kms_flip_start_insert_failed)
            .saturating_add(self.drm_fence_insert_failed)
            .saturating_add(self.process_lifecycle_insert_failed)
            .saturating_add(self.drm_fence_ambiguous_waiter)
            .saturating_add(self.block_submitter_ambiguous)
            .saturating_add(self.consumer_lost_intervals)
            .saturating_add(self.consumer_lost_frames)
            .saturating_add(self.consumer_lost_events)
            .saturating_add(self.frame_rows_lost)
    }
}

impl DropCountersSnapshot {
    /// Losses since `previous`. The BPF counters are cumulative for the lifetime of the loaded
    /// program, so a field that went down means the program was reloaded and restarted at zero.
    pub fn delta_since(&self, previous: &Self) -> Self {
        let step = |now: u64, before: u64| if now >= before { now - before } else { now };
        // A different load of the programs means the kernel counters restarted at zero: what they read now is all
        // new, even if it already passed the old reading (5, reload, 8 is 8 lost, not 3).
        let reloaded = self.load_generation != previous.load_generation;
        let kernel = |now: u64, before: u64| if reloaded { now } else { step(now, before) };
        Self {
            load_generation: self.load_generation,
            unreadable_counters: self.unreadable_counters,
            wakeup_data_insert_failed: kernel(
                self.wakeup_data_insert_failed,
                previous.wakeup_data_insert_failed,
            ),
            wakeup_data_stale_entries: kernel(
                self.wakeup_data_stale_entries,
                previous.wakeup_data_stale_entries,
            ),
            wakeup_data_replaced_entries: kernel(
                self.wakeup_data_replaced_entries,
                previous.wakeup_data_replaced_entries,
            ),
            wakeup_data_consumed_read_failed: kernel(
                self.wakeup_data_consumed_read_failed,
                previous.wakeup_data_consumed_read_failed,
            ),
            ringbuf_reserve_failed: kernel(
                self.ringbuf_reserve_failed,
                previous.ringbuf_reserve_failed,
            ),
            irq_start_times_insert_failed: kernel(
                self.irq_start_times_insert_failed,
                previous.irq_start_times_insert_failed,
            ),
            block_start_insert_failed: kernel(
                self.block_start_insert_failed,
                previous.block_start_insert_failed,
            ),
            block_fallback_key_collisions: kernel(
                self.block_fallback_key_collisions,
                previous.block_fallback_key_collisions,
            ),
            cpu_accounting_untracked: kernel(
                self.cpu_accounting_untracked,
                previous.cpu_accounting_untracked,
            ),
            block_zero_keys: kernel(self.block_zero_keys, previous.block_zero_keys),
            drm_fence_missing_start: kernel(
                self.drm_fence_missing_start,
                previous.drm_fence_missing_start,
            ),
            kms_flip_start_insert_failed: kernel(
                self.kms_flip_start_insert_failed,
                previous.kms_flip_start_insert_failed,
            ),
            drm_fence_insert_failed: kernel(
                self.drm_fence_insert_failed,
                previous.drm_fence_insert_failed,
            ),
            process_lifecycle_insert_failed: kernel(
                self.process_lifecycle_insert_failed,
                previous.process_lifecycle_insert_failed,
            ),
            drm_fence_ambiguous_waiter: kernel(
                self.drm_fence_ambiguous_waiter,
                previous.drm_fence_ambiguous_waiter,
            ),
            block_submitter_ambiguous: kernel(
                self.block_submitter_ambiguous,
                previous.block_submitter_ambiguous,
            ),
            consumer_lost_intervals: step(
                self.consumer_lost_intervals,
                previous.consumer_lost_intervals,
            ),
            consumer_lost_frames: step(self.consumer_lost_frames, previous.consumer_lost_frames),
            consumer_lost_events: step(self.consumer_lost_events, previous.consumer_lost_events),
            frame_rows_lost: step(self.frame_rows_lost, previous.frame_rows_lost),
        }
    }
}

impl LoadedEbpf {
    pub fn snapshot_drop_counters(&self) -> DropCountersSnapshot {
        // A counter that cannot be read is not a counter at zero.
        let mut unreadable = 0;
        let mut read = |key| {
            drop_counter_value(&self.drop_counters, key).unwrap_or_else(|| {
                unreadable += 1;
                0
            })
        };
        DropCountersSnapshot {
            load_generation: self.load_generation,
            wakeup_data_insert_failed: read(DROP_WAKEUP_DATA_INSERT_FAILED),
            wakeup_data_stale_entries: read(DROP_WAKEUP_DATA_STALE_ENTRY),
            wakeup_data_consumed_read_failed: read(DROP_WAKEUP_DATA_CONSUMED_READ_FAILED),
            ringbuf_reserve_failed: read(DROP_RINGBUF_RESERVE_FAILED),
            irq_start_times_insert_failed: read(DROP_IRQ_START_TIMES_INSERT_FAILED),
            block_start_insert_failed: read(DROP_BLOCK_START_INSERT_FAILED),
            block_fallback_key_collisions: read(DROP_BLOCK_FALLBACK_KEY_COLLISION),
            wakeup_data_replaced_entries: read(DROP_WAKEUP_DATA_REPLACED_ENTRY),
            cpu_accounting_untracked: read(DROP_CPU_ACCOUNTING_UNTRACKED),
            block_zero_keys: read(DROP_BLOCK_ZERO_KEY),
            drm_fence_missing_start: read(DROP_DRM_FENCE_MISSING_START),
            kms_flip_start_insert_failed: read(DROP_KMS_FLIP_START_INSERT_FAILED),
            drm_fence_insert_failed: read(DROP_DRM_FENCE_INSERT_FAILED),
            process_lifecycle_insert_failed: read(DROP_PROCESS_LIFECYCLE_INSERT_FAILED),
            drm_fence_ambiguous_waiter: read(DROP_DRM_FENCE_AMBIGUOUS_WAITER),
            block_submitter_ambiguous: read(DROP_BLOCK_SUBMITTER_AMBIGUOUS),
            // Userspace delivery losses are not kernel counters; the event bus stamps them.
            ..DropCountersSnapshot::default()
        }
    }
}

fn drop_counter_value(counters: &PerCpuArray<MapData, u64>, key: u32) -> Option<u64> {
    counters
        .get(&key, 0)
        .ok()
        .map(|values| values.iter().copied().sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_sector_warning_describes_dropped_ambiguous_samples_not_misattribution() {
        let warning = BlockIoCorrelationBasis::DevSector.warning().unwrap();

        assert!(warning.contains("Ambiguous fallback samples are dropped"));
        assert!(warning.contains("coverage may be incomplete"));
        assert!(!warning.contains("misattribution"));
    }

    #[test]
    fn disabled_block_io_basis_reports_unavailable_correlation() {
        assert_eq!(BlockIoCorrelationBasis::Disabled.as_str(), "unavailable");
        assert_eq!(BlockIoCorrelationBasis::Disabled.confidence(), "none");
        assert!(
            BlockIoCorrelationBasis::Disabled
                .warning()
                .unwrap()
                .contains("unavailable")
        );
        assert_eq!(
            BlockIoCorrelationBasis::from_str("unavailable"),
            BlockIoCorrelationBasis::Disabled
        );
    }

    #[test]
    fn unverified_native_cgroup_filter_is_requested_but_not_active() {
        let status = NativeCgroupFilterStatus::unverified_directory_inode(
            "/sys/fs/cgroup/game.slice".to_owned(),
            42,
        );

        assert!(status.enabled);
        assert!(!status.active);
        assert!(!status.verified);
        assert!(
            status
                .warning
                .as_deref()
                .is_some_and(|warning| warning.contains("not activated"))
        );
    }

    #[test]
    fn verified_native_cgroup_filter_is_active_without_warning() {
        let status = NativeCgroupFilterStatus::verified_directory_inode(
            "/sys/fs/cgroup/game.slice".to_owned(),
            42,
        );

        assert!(status.enabled);
        assert!(status.active);
        assert!(status.verified);
        assert_eq!(status.warning, None);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EbpfMapSizing {
    pub(crate) events_ringbuf_bytes: u32,
    pub(crate) wakeup_data_entries: u32,
    pub(crate) target_pids_entries: u32,
    pub(crate) target_cgroup_ids_entries: u32,
    pub(crate) target_irqs_entries: u32,
    pub(crate) runnable_task_cpu_entries: u32,
    pub(crate) prev_faults_entries: u32,
    pub(crate) irq_start_entries: u32,
    pub(crate) block_start_entries: u32,
    pub(crate) kms_flip_start_entries: u32,
    pub(crate) drm_fence_wait_start_entries: u32,
    pub(crate) drm_fence_signal_entries: u32,
    pub(crate) locked_memory_limit_bytes: Option<u64>,
    pub(crate) available_memory_bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemlockPolicyReport {
    pub before_limit_bytes: Option<u64>,
    pub after_limit_bytes: Option<u64>,
    pub raise_attempted: bool,
    pub raise_succeeded: bool,
    pub raise_error: Option<String>,
}

fn is_zero_generation(generation: &u64) -> bool {
    *generation == 0
}

#[cfg(test)]
mod frame_loss_tests {
    use super::*;

    #[test]
    fn lost_frame_rows_are_part_of_the_loss_total_and_of_its_change() {
        let at = |frame_rows_lost| DropCountersSnapshot {
            frame_rows_lost,
            ..Default::default()
        };
        assert_eq!(at(3).total(), 3);
        assert_eq!(at(3).total_excluding_block_io(), 3);
        assert_eq!(at(5).delta_since(&at(3)).frame_rows_lost, 2);
    }
}
