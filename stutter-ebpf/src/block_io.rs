//! Block I/O tracepoint implementation helpers.
//!
//! Keeps request correlation and event emission out of the eBPF crate entrypoint file.

use aya_ebpf::{helpers::bpf_ktime_get_ns, programs::TracePointContext};
use stutter_common::{
    BlockIoEvent, DROP_BLOCK_FALLBACK_KEY_COLLISION, DROP_BLOCK_START_INSERT_FAILED,
    DROP_BLOCK_ZERO_KEY, EVENT_BLOCK_IO,
    tracepoint_offsets::{BLOCK_RQ_DEV_OFFSET, BLOCK_RQ_SECTOR_OFFSET},
};

use crate::{
    block_flight::{InFlightMaps, IoStart},
    block_queue::{issued_request_key, read_rwbs, read_u32_or_zero, take_queuer},
    counts_and_keys::{
        InFlight, Issued, block_request_key, complete_in_flight, issue_in_flight, measured_thread,
    },
    drop_counters::increment_drop_counter,
    trace_offsets::{
        BLOCK_RQ_COMPLETE_NR_SECTOR_OFFSET, BLOCK_RQ_COMPLETE_RWBS_OFFSET, BLOCK_RQ_KEY_OFFSET,
    },
    trace_read::{read_u32, read_u64},
};

#[inline(always)]
pub(crate) fn try_block_rq_issue(ctx: TracePointContext) -> u32 {
    let mut dev: u32 = 0;
    if !read_u32(&ctx, BLOCK_RQ_DEV_OFFSET, &mut dev) {
        return 1;
    }
    let mut sector: u64 = 0;
    if !read_u64(&ctx, BLOCK_RQ_SECTOR_OFFSET, &mut sector) {
        return 1;
    }
    // Only a request a target thread submitted is measured, whoever issues it.
    let tid = measured_thread(take_queuer(dev, sector));
    let using_fallback_key =
        unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) } == 0;
    // A request pointer names one request; the fallback key also has to know of the others.
    if tid.is_none() && !using_fallback_key {
        return 0;
    }
    let key = issued_request_key(&ctx, sector, dev);
    if key == 0 {
        increment_drop_counter(DROP_BLOCK_ZERO_KEY);
        return 0;
    }
    let ts = unsafe { bpf_ktime_get_ns() };
    let start = tid.map(|tid| IoStart { ts, tid });

    if using_fallback_key {
        match issue_in_flight(&mut InFlightMaps, key, start) {
            Issued::Tracked | Issued::Untracked => {}
            Issued::Collided => increment_drop_counter(DROP_BLOCK_FALLBACK_KEY_COLLISION),
            Issued::Failed => increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED),
        }
    } else if let Some(start) = start
        && !InFlightMaps.put_start(key, start)
    {
        increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED);
    }

    0
}

#[inline(always)]
pub(crate) fn try_block_rq_complete(ctx: TracePointContext) -> u32 {
    let mut dev: u32 = 0;
    if !read_u32(&ctx, BLOCK_RQ_DEV_OFFSET, &mut dev) {
        return 1;
    }
    let mut sector: u64 = 0;
    if !read_u64(&ctx, BLOCK_RQ_SECTOR_OFFSET, &mut sector) {
        return 1;
    }

    let nr_sector_offset =
        unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_COMPLETE_NR_SECTOR_OFFSET) };
    let nr_sector = read_u32_or_zero(&ctx, nr_sector_offset);

    let request_key_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) };

    let key = if request_key_offset != 0 {
        unsafe { ctx.read_at::<u64>(request_key_offset as usize).unwrap_or(0) }
    } else {
        let rwbs_offset =
            unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_COMPLETE_RWBS_OFFSET) };

        block_request_key(
            sector,
            dev,
            nr_sector,
            u64::from_ne_bytes(read_rwbs(&ctx, rwbs_offset)),
        )
    };

    if key == 0 {
        increment_drop_counter(DROP_BLOCK_ZERO_KEY);
        return 0;
    }

    let ended = if request_key_offset == 0 {
        complete_in_flight(&mut InFlightMaps, key)
    } else {
        let started = InFlightMaps.start(key);
        InFlightMaps.drop_start(key);
        started
    };
    let Some(start) = ended else {
        return 0;
    };

    let now = unsafe { bpf_ktime_get_ns() };
    let duration_ns = now.saturating_sub(start.ts);

    let rwbs_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_COMPLETE_RWBS_OFFSET) };
    let rwbs = read_rwbs(&ctx, rwbs_offset);

    emit_ringbuf_event!(
        BlockIoEvent,
        return 0,
        BlockIoEvent {
            kind: EVENT_BLOCK_IO,
            tid: start.tid,
            dev,
            nr_sector,
            sector,
            duration_ns,
            timestamp_ns: now,
            rwbs,
        }
    );

    0
}
