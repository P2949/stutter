//! Block requests as they are queued: which thread submitted each, and the keys that name them.
//!
//! The thread that issues a request is often not the one that submitted it: a kernel worker or
//! another submitter dispatches a queued one, under an I/O scheduler or none.

use aya_ebpf::{
    helpers::bpf_get_current_pid_tgid,
    macros::map,
    maps::{HashMap, LruHashMap},
    programs::TracePointContext,
};
use stutter_common::{
    DROP_BLOCK_FALLBACK_KEY_COLLISION, DROP_BLOCK_START_INSERT_FAILED,
    tracepoint_offsets::{BLOCK_RQ_DEV_OFFSET, BLOCK_RQ_SECTOR_OFFSET},
};

use crate::{
    counts_and_keys::{
        FOREIGN_QUEUER, Queued, QueuedKey, QueuedRequests, block_request_key, queued_key,
        record_queued, terminated_rwbs,
    },
    drop_counters::increment_drop_counter,
    map_limits::BLOCK_START_MAP_MAX_ENTRIES,
    target_filter::is_target_pid_or_current_cgroup,
    trace_offsets::{
        BLOCK_RQ_ISSUE_NR_SECTOR_OFFSET, BLOCK_RQ_ISSUE_RWBS_OFFSET, BLOCK_RQ_KEY_OFFSET,
    },
    trace_read::{read_u32, read_u64},
};

/// The submitting thread of each request not yet issued, by disk and start sector. They are what
/// a `block_getrq` record and the issue of its request share: back merges change the size.
#[map]
static BLOCK_QUEUED: LruHashMap<QueuedKey, u32> =
    LruHashMap::<QueuedKey, u32>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

/// The whole disk of each partition, filled by user space before the programs are attached.
#[map]
static BLOCK_DISK: HashMap<u32, u32> = HashMap::<u32, u32>::with_max_entries(4096, 0);

const BPF_NOEXIST: u64 = 1;

struct QueuedMap;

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
    fn holds(&self, key: &QueuedKey) -> bool {
        unsafe { BLOCK_QUEUED.get(key) }.is_some()
    }

    #[inline(always)]
    fn replace(&mut self, key: &QueuedKey, queuer: u32) -> bool {
        if BLOCK_QUEUED.insert(key, &queuer, 0).is_err() {
            return false;
        }
        true
    }
}

/// The key that pairs an issued request with its completion.
#[inline(always)]
pub(crate) fn issued_request_key(ctx: &TracePointContext, sector: u64, dev: u32) -> u64 {
    let request_key_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) };
    if request_key_offset != 0 {
        return unsafe { ctx.read_at::<u64>(request_key_offset as usize).unwrap_or(0) };
    }
    let nr_sector_offset =
        unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_ISSUE_NR_SECTOR_OFFSET) };
    let rwbs_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_ISSUE_RWBS_OFFSET) };
    block_request_key(
        sector,
        dev,
        read_u32_or_zero(ctx, nr_sector_offset),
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

/// Takes what was recorded when the request starting at `sector` of the disk `dev` was
/// allocated, if it was.
#[inline(always)]
pub(crate) fn take_queuer(dev: u32, sector: u64) -> Option<u32> {
    let key = queued_key(sector, dev, None);
    let queuer = unsafe { BLOCK_QUEUED.get(&key) }.copied()?;
    let _ = BLOCK_QUEUED.remove(&key);
    Some(queuer)
}

/// Records which thread allocated a request, a foreign thread included, so that a target thread
/// which later issues it is not measured for it. `block_getrq` puts the sector where the request
/// tracepoints do.
#[inline(always)]
pub(crate) fn try_block_getrq(ctx: TracePointContext) -> u32 {
    let mut dev: u32 = 0;
    if !read_u32(&ctx, BLOCK_RQ_DEV_OFFSET, &mut dev) {
        return 1;
    }
    let mut sector: u64 = 0;
    if !read_u64(&ctx, BLOCK_RQ_SECTOR_OFFSET, &mut sector) {
        return 1;
    }
    let tid = (bpf_get_current_pid_tgid() & 0xffff_ffff) as u32;
    let queuer = if is_target_pid_or_current_cgroup(tid) {
        tid
    } else {
        FOREIGN_QUEUER
    };
    let disk = unsafe { BLOCK_DISK.get(&dev) }.copied();
    match record_queued(&mut QueuedMap, &queued_key(sector, dev, disk), queuer) {
        Queued::Recorded => {}
        Queued::Ambiguous => increment_drop_counter(DROP_BLOCK_FALLBACK_KEY_COLLISION),
        Queued::Failed => increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED),
    }
    0
}
