//! Block requests as they are queued: which thread submitted each, and the keys that name them.
//!
//! The thread that issues a request is often not the one that submitted it: a kernel worker or
//! another submitter dispatches a queued one, under an I/O scheduler or none.

use aya_ebpf::{
    helpers::bpf_get_current_pid_tgid, macros::map, maps::HashMap, programs::TracePointContext,
};
use stutter_common::{
    DROP_BLOCK_START_INSERT_FAILED,
    tracepoint_offsets::{BLOCK_RQ_DEV_OFFSET, BLOCK_RQ_NR_SECTOR_OFFSET, BLOCK_RQ_SECTOR_OFFSET},
};

use crate::{
    block_flight::InFlightMaps,
    counts_and_keys::{
        Contested, FOREIGN_QUEUER, Queued, QueuedKey, QueuedRequests, block_request_key,
        front_merged, issued_queuer, queued_key, record_allocated, requeued, take_queued,
        terminated_rwbs,
    },
    drop_counters::increment_drop_counter,
    map_limits::BLOCK_START_MAP_MAX_ENTRIES,
    target_filter::is_target_pid_or_current_cgroup,
    trace_offsets::{
        BLOCK_RQ_ISSUE_RWBS_OFFSET, BLOCK_RQ_KEY_OFFSET, BLOCK_RQ_REQUEUE_RWBS_OFFSET,
    },
    trace_read::{read_u32, read_u64},
};

/// The submitting thread of each request not yet issued, by disk and start sector. They are what
/// a `block_getrq` record and the issue of its request share: back merges change the size.
#[map]
static BLOCK_QUEUED: HashMap<QueuedKey, u32> =
    HashMap::<QueuedKey, u32>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

const BPF_NOEXIST: u64 = 1;

struct QueuedMap;

impl Contested for QueuedMap {
    #[inline(always)]
    fn mark(&mut self, key: u64) -> bool {
        InFlightMaps.mark(key)
    }

    #[inline(always)]
    fn marked(&self, key: u64) -> bool {
        InFlightMaps.marked(key)
    }

    #[inline(always)]
    fn lose_track(&mut self) {
        InFlightMaps.lose_track();
    }

    #[inline(always)]
    fn lost_track(&self) -> bool {
        InFlightMaps.lost_track()
    }
}

impl QueuedRequests for QueuedMap {
    #[inline(always)]
    fn insert_new(&mut self, key: &QueuedKey, queuer: u32) -> bool {
        // A refusal is counted by the caller, as an ambiguous place or a failed insert.
        if BLOCK_QUEUED.insert(key, &queuer, BPF_NOEXIST).is_err() {
            return false;
        }
        true
    }

    #[inline(always)]
    fn get(&self, key: &QueuedKey) -> Option<u32> {
        unsafe { BLOCK_QUEUED.get(key) }.copied()
    }

    #[inline(always)]
    fn remove(&mut self, key: &QueuedKey) {
        let _ = BLOCK_QUEUED.remove(key);
    }
}

/// The key that pairs an issued request with its completion.
#[inline(always)]
pub(crate) fn issued_request_key(ctx: &TracePointContext, sector: u64, dev: u32) -> u64 {
    let request_key_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) };
    if request_key_offset != 0 {
        return unsafe { ctx.read_at::<u64>(request_key_offset as usize).unwrap_or(0) };
    }
    let rwbs_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_ISSUE_RWBS_OFFSET) };
    // Without the size: a partial completion names a smaller one, and overlapping requests must meet.
    block_request_key(
        sector,
        dev,
        0,
        u64::from_ne_bytes(read_rwbs(ctx, rwbs_offset)),
    )
}

#[inline(always)]
pub(crate) fn read_u32_or_zero(ctx: &TracePointContext, offset: u32) -> u32 {
    if offset == 0 {
        return 0;
    }

    unsafe { ctx.read_at::<u32>(offset as usize).unwrap_or(0) }
}

/// The request flags at `offset`, zeroed after their terminator; all zero without the field.
#[inline(always)]
pub(crate) fn read_rwbs(ctx: &TracePointContext, offset: u32) -> [u8; 8] {
    if offset == 0 {
        return [0; 8];
    }

    terminated_rwbs(unsafe { ctx.read_at(offset as usize).unwrap_or([0; 8]) })
}

/// Takes what was recorded when the request of `nr_sector` sectors starting at `sector` of the disk `dev` was
/// allocated, if it was.
#[inline(always)]
pub(crate) fn take_queuer(dev: u32, sector: u64, nr_sector: Option<u32>) -> Option<u32> {
    issued_queuer(&mut QueuedMap, &queued_key(sector, dev), nr_sector)
}

/// Records which thread allocated a request, a foreign thread included, so that a target thread
/// which later issues it is not measured for it. `block_getrq` puts the sector where the request
/// tracepoints do.
#[inline(always)]
pub(crate) fn try_block_getrq(ctx: TracePointContext) -> u32 {
    let Some((dev, sector, nr_sector)) = read_extent(&ctx) else {
        return 1;
    };
    let tid = (bpf_get_current_pid_tgid() & 0xffff_ffff) as u32;
    let queuer = if is_target_pid_or_current_cgroup(tid) {
        tid
    } else {
        FOREIGN_QUEUER
    };
    let key = queued_key(sector, dev);
    if let Some(outcome) = record_allocated(&mut QueuedMap, &key, nr_sector, queuer) {
        count_queued(outcome);
    }
    0
}

/// A bio merged in front of a queued request lowers the request's start. `block_bio_frontmerge` names the bio.
#[inline(always)]
pub(crate) fn try_block_bio_frontmerge(ctx: TracePointContext) -> u32 {
    let Some((dev, sector, nr_sector)) = read_extent(&ctx) else {
        return 1;
    };
    count_queued(front_merged(&mut QueuedMap, dev, sector, nr_sector));
    0
}

/// A request merged into another never issues, so it is no longer pending at its place.
#[inline(always)]
pub(crate) fn try_block_rq_merge(ctx: TracePointContext) -> u32 {
    let Some((dev, sector)) = read_place(&ctx) else {
        return 1;
    };
    let _ = take_queued(&mut QueuedMap, &queued_key(sector, dev));
    0
}

/// A requeued request issues again. It is pending at its place, with no submitter to measure, so
/// that its second issue cannot take what a request allocated there since recorded. Under a fallback
/// key its first start is dropped, or its own second issue would meet it there and contest the key.
#[inline(always)]
pub(crate) fn try_block_rq_requeue(ctx: TracePointContext) -> u32 {
    let Some((dev, sector, nr_sector)) = read_extent(&ctx) else {
        return 1;
    };
    let fallback_key = (unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) } == 0)
        .then(|| {
            let offset =
                unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_REQUEUE_RWBS_OFFSET) };
            block_request_key(sector, dev, 0, u64::from_ne_bytes(read_rwbs(&ctx, offset)))
        });
    let key = queued_key(sector, dev);
    if let Some(outcome) = requeued(
        &mut QueuedMap,
        &mut InFlightMaps,
        &key,
        nr_sector,
        fallback_key,
    ) {
        count_queued(outcome);
    }
    0
}

#[inline(always)]
fn read_extent(ctx: &TracePointContext) -> Option<(u32, u64, u32)> {
    let (dev, sector) = read_place(ctx)?;
    let mut nr_sector: u32 = 0;
    read_u32(ctx, BLOCK_RQ_NR_SECTOR_OFFSET, &mut nr_sector).then_some((dev, sector, nr_sector))
}

#[inline(always)]
fn read_place(ctx: &TracePointContext) -> Option<(u32, u64)> {
    let mut dev: u32 = 0;
    let mut sector: u64 = 0;
    (read_u32(ctx, BLOCK_RQ_DEV_OFFSET, &mut dev)
        && read_u64(ctx, BLOCK_RQ_SECTOR_OFFSET, &mut sector))
    .then_some((dev, sector))
}

#[inline(always)]
fn count_queued(outcome: Queued) {
    match outcome {
        // Counted where the request it costs is issued.
        Queued::Recorded | Queued::Ambiguous => {}
        Queued::Failed => increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED),
    }
}
