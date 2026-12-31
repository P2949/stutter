//! Block I/O tracepoint implementation helpers.
//!
//! Keeps request correlation and event emission out of the eBPF crate entrypoint file.

use aya_ebpf::{helpers::bpf_ktime_get_ns, programs::TracePointContext};
use stutter_common::{
    BlockIoEvent, DROP_BLOCK_FALLBACK_KEY_COLLISION, DROP_BLOCK_START_INSERT_FAILED,
    DROP_BLOCK_SUBMITTER_AMBIGUOUS, DROP_BLOCK_ZERO_KEY, EVENT_BLOCK_IO,
    tracepoint_offsets::{BLOCK_RQ_DEV_OFFSET, BLOCK_RQ_SECTOR_OFFSET},
};

use crate::{
    block_flight::InFlightMaps,
    block_queue::{issued_request_key, read_rwbs, read_u32_or_zero, take_queuer},
    counts_and_keys::{
        AMBIGUOUS_QUEUER, Completed, FOREIGN_QUEUER, InFlight, IoStart, block_request_key,
        complete_in_flight, issue_in_flight, measured_thread,
    },
    drop_counters::increment_drop_counter,
    trace_offsets::{
        BLOCK_RQ_COMPLETE_ERROR_OFFSET, BLOCK_RQ_COMPLETE_NR_SECTOR_OFFSET,
        BLOCK_RQ_COMPLETE_RWBS_OFFSET, BLOCK_RQ_ISSUE_NR_SECTOR_OFFSET, BLOCK_RQ_KEY_OFFSET,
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
    let nr_sector_offset =
        unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_ISSUE_NR_SECTOR_OFFSET) };
    let nr_sector = read_u32_or_zero(&ctx, nr_sector_offset);
    // Only a request a target thread submitted is measured, whoever issues it.
    let queuer = take_queuer(dev, sector, (nr_sector_offset != 0).then_some(nr_sector));
    if queuer == Some(AMBIGUOUS_QUEUER) {
        increment_drop_counter(DROP_BLOCK_SUBMITTER_AMBIGUOUS);
    }
    let tid = measured_thread(queuer);
    let using_fallback_key =
        unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_KEY_OFFSET) } == 0;
    let key = issued_request_key(&ctx, sector, dev);
    if key == 0 {
        increment_drop_counter(DROP_BLOCK_ZERO_KEY);
        return 0;
    }
    let start = IoStart {
        ts: unsafe { bpf_ktime_get_ns() },
        tid: tid.unwrap_or(FOREIGN_QUEUER),
        nr_sector,
    };

    if using_fallback_key {
        // Every request is recorded, so that none can pass for another under the same key.
        if !issue_in_flight(&mut InFlightMaps, key, start) {
            increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED);
        }
    } else {
        // A request pointer names one request in flight; what an earlier one left under it is stale.
        InFlightMaps.drop_start(key);
        if tid.is_some() && !InFlightMaps.put_new_start(key, start) {
            increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED);
        }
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

    let rwbs_offset = unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_COMPLETE_RWBS_OFFSET) };
    let rwbs = read_rwbs(&ctx, rwbs_offset);
    let flags = u64::from_ne_bytes(rwbs);
    let key = if request_key_offset != 0 {
        unsafe { ctx.read_at::<u64>(request_key_offset as usize).unwrap_or(0) }
    } else {
        block_request_key(sector, dev, 0, flags)
    };

    if key == 0 {
        increment_drop_counter(DROP_BLOCK_ZERO_KEY);
        return 0;
    }

    let ended = if request_key_offset == 0 {
        let rest = block_request_key(sector.wrapping_add(u64::from(nr_sector)), dev, 0, flags);
        let error_offset =
            unsafe { core::ptr::read_volatile(&raw const BLOCK_RQ_COMPLETE_ERROR_OFFSET) };
        let failed = read_u32_or_zero(&ctx, error_offset) != 0;
        match complete_in_flight(&mut InFlightMaps, key, nr_sector, rest, failed) {
            Completed::Measured(start) => Some(start),
            Completed::Refused => {
                increment_drop_counter(DROP_BLOCK_FALLBACK_KEY_COLLISION);
                None
            }
            Completed::Nothing => None,
            Completed::Lost => {
                increment_drop_counter(DROP_BLOCK_START_INSERT_FAILED);
                None
            }
        }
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
