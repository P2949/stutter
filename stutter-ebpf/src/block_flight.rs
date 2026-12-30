//! What the block programs keep between events: the start of each request in flight, and the places and keys where
//! two requests have met. Neither map evicts. A record that cannot be stored costs measurements, never credit.

use aya_ebpf::{macros::map, maps::HashMap};

use crate::{
    counts_and_keys::{Contested, InFlight, IoStart},
    map_limits::BLOCK_START_MAP_MAX_ENTRIES,
};

#[map]
static BLOCK_START: HashMap<u64, IoStart> =
    HashMap::<u64, IoStart>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

/// Places and fallback keys where requests have met.
#[map]
static BLOCK_SHARED: HashMap<u64, u32> =
    HashMap::<u64, u32>::with_max_entries(BLOCK_START_MAP_MAX_ENTRIES, 0);

/// Set once a mark could not be stored, and read by every CPU until the next load.
static mut BLOCK_LOST_TRACK: u32 = 0;

const BPF_NOEXIST: u64 = 1;

pub(crate) struct InFlightMaps;

impl Contested for InFlightMaps {
    #[inline(always)]
    fn mark(&mut self, key: u64) -> bool {
        // A mark already there is a mark kept. A refusal is the caller's to act on.
        if BLOCK_SHARED.insert(key, 1, 0).is_err() {
            return false;
        }
        true
    }

    #[inline(always)]
    fn marked(&self, key: u64) -> bool {
        unsafe { BLOCK_SHARED.get(key) }.is_some()
    }

    #[inline(always)]
    fn lose_track(&mut self) {
        unsafe { core::ptr::write_volatile(&raw mut BLOCK_LOST_TRACK, 1) };
    }

    #[inline(always)]
    fn lost_track(&self) -> bool {
        unsafe { core::ptr::read_volatile(&raw const BLOCK_LOST_TRACK) != 0 }
    }
}

impl InFlight for InFlightMaps {
    #[inline(always)]
    fn put_new_start(&mut self, key: u64, start: IoStart) -> bool {
        if BLOCK_START.insert(key, start, BPF_NOEXIST).is_err() {
            return false;
        }
        true
    }

    #[inline(always)]
    fn start(&self, key: u64) -> Option<IoStart> {
        unsafe { BLOCK_START.get(key) }.copied()
    }

    #[inline(always)]
    fn drop_start(&mut self, key: u64) {
        let _ = BLOCK_START.remove(key);
    }
}
