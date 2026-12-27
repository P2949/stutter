//! Requests in flight between issue and completion: the start of each measured one, and how many others share
//! its fallback key.

use aya_ebpf::{macros::map, maps::LruHashMap};

use crate::{counts_and_keys::InFlight, map_limits::BLOCK_START_MAP_MAX_ENTRIES};

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct IoStart {
    pub(crate) ts: u64,
    pub(crate) tid: u32,
}

#[map]
static BLOCK_START: LruHashMap<u64, IoStart> =
    LruHashMap::<u64, IoStart>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

/// How many requests in flight under a fallback key no start stands for. Its own map, so that
/// unrelated system I/O cannot evict target entries from the start map.
#[map]
static BLOCK_SHARED: LruHashMap<u64, u32> =
    LruHashMap::<u64, u32>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

pub(crate) struct InFlightMaps;

impl InFlight for InFlightMaps {
    type Start = IoStart;

    #[inline(always)]
    fn start(&self, key: u64) -> Option<IoStart> {
        unsafe { BLOCK_START.get(key) }.copied()
    }

    #[inline(always)]
    fn put_start(&mut self, key: u64, start: IoStart) -> bool {
        // A refusal is counted by the caller.
        if BLOCK_START.insert(key, start, 0).is_err() {
            return false;
        }
        true
    }

    #[inline(always)]
    fn drop_start(&mut self, key: u64) {
        let _ = BLOCK_START.remove(key);
    }

    #[inline(always)]
    fn others(&self, key: u64) -> u32 {
        unsafe { BLOCK_SHARED.get(key) }.copied().unwrap_or(0)
    }

    #[inline(always)]
    fn set_others(&mut self, key: u64, others: u32) -> bool {
        if others == 0 {
            let _ = BLOCK_SHARED.remove(key);
        } else if BLOCK_SHARED.insert(key, others, 0).is_err() {
            return false;
        }
        true
    }
}
