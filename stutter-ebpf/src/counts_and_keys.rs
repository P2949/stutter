//! Counter arithmetic and display identity with no BPF dependency, so the host tests compile this same file.

/// A decrement whose increment was never seen wraps below zero; that reads as none.
#[inline(always)]
pub(crate) fn clamped_count(raw: u32) -> u32 {
    if (raw as i32) < 0 { 0 } else { raw }
}

/// Waker and switching CPUs update the same slot, so the change must be a single atomic add.
#[inline(always)]
pub(crate) fn add_to_count(slot: *mut u32, delta: u32) {
    // `core` offers no atomic types on this target, so this is the BPF atomic add itself.
    #[cfg(target_arch = "bpf")]
    unsafe {
        core::arch::asm!(
            "lock *(u32 *)({slot} + 0) += {delta}",
            slot = in(reg) slot,
            delta = in(reg) u64::from(delta),
            options(nostack),
        );
    }
    #[cfg(not(target_arch = "bpf"))]
    unsafe { core::sync::atomic::AtomicU32::from_ptr(slot) }
        .fetch_add(delta, core::sync::atomic::Ordering::Relaxed);
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KmsFlipKey {
    pub has_crtc: u32,
    pub provider: u32,
    pub card_minor_known: u32,
    pub card_minor: u32,
    pub crtc_id: u32,
    pub pipe: u32,
}

/// Fills the identity from the fields a record has, each given as `(present, value)`. Returns false when the record
/// names no display: index 0 is the first CRTC, so presence decides, never the number.
#[inline(always)]
pub(crate) fn fill_display_identity(
    key: &mut KmsFlipKey,
    provider: u32,
    (has_card_minor, card_minor): (bool, u32),
    (has_crtc, crtc_id): (bool, u32),
    (has_pipe, pipe): (bool, u32),
) -> bool {
    if !has_crtc && !has_pipe {
        return false;
    }

    // Provider separates i915/amdgpu/generic DRM namespaces. card_minor_known
    // separates known card0 from unknown-card events; request correlation is
    // skipped when the tracepoint format lacks a same-provider device identity.
    key.provider = provider;
    key.card_minor_known = has_card_minor as u32;
    key.card_minor = card_minor;
    key.has_crtc = has_crtc as u32;
    key.crtc_id = crtc_id;
    key.pipe = pipe;
    true
}

/// What a wait start does to its fence's waiter count.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WaitStart {
    /// The thread already waits on this fence: which wait the next done ends is not known.
    Ambiguous,
    Waiting(u32),
}

#[inline(always)]
pub(crate) fn wait_started(thread_already_waits: bool, waiters: u32) -> WaitStart {
    if thread_already_waits {
        WaitStart::Ambiguous
    } else {
        WaitStart::Waiting(waiters.saturating_add(1))
    }
}

/// What a paired wait done does to its fence's waiter count.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WaitDone {
    /// Others still wait, so the signal time stays.
    Others(u32),
    /// The last waiter releases the count and the signal time.
    Last,
    /// The count was evicted: which waiters remain is not known.
    CountLost,
}

#[inline(always)]
pub(crate) fn wait_done(waiters: Option<u32>) -> WaitDone {
    match waiters {
        Some(waiters) if waiters > 1 => WaitDone::Others(waiters - 1),
        Some(_) => WaitDone::Last,
        None => WaitDone::CountLost,
    }
}

/// What correlates a request's insert, issue and completion on a kernel whose tracepoints carry
/// no request pointer. A field the kernel does not expose is passed as zero.
#[inline(always)]
pub(crate) fn block_request_key(sector: u64, dev: u32, nr_sector: u32, rwbs: u64) -> u64 {
    sector.wrapping_mul(11400714819323198485)
        ^ u64::from(dev).wrapping_mul(14029467366897019727)
        ^ u64::from(nr_sector).wrapping_mul(11500714819323198485)
        ^ rwbs.wrapping_mul(11600714819323198485)
}
/// Recorded for a request a thread outside the target queued. No thread has this id in user space.
pub(crate) const FOREIGN_QUEUER: u32 = 0;

/// Recorded when a second request is queued at the same place of a disk before the first is
/// issued: which thread queued which is not known.
pub(crate) const AMBIGUOUS_QUEUER: u32 = u32::MAX;

/// Where a queued request starts. Two disks number their sectors independently, so the sector
/// alone does not name a request.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct QueuedKey {
    pub sector: u64,
    pub disk: u32,
    /// Always zero: the kernel hashes every byte of a map key.
    pub pad: u32,
}

/// The key of the request on `dev`. `block_getrq` names a partition, the request tracepoints name
/// its whole disk, which is `disk` for a partition and nothing for a device that is its own disk.
#[inline(always)]
pub(crate) fn queued_key(sector: u64, dev: u32, disk: Option<u32>) -> QueuedKey {
    QueuedKey {
        sector,
        disk: match disk {
            Some(disk) => disk,
            None => dev,
        },
        pad: 0,
    }
}

/// The map of queued submitters. Its value is the submitter and how many requests are pending at that place.
pub(crate) trait QueuedRequests {
    /// Adds an entry only where there is none.
    fn insert_new(&mut self, key: &QueuedKey, value: u64) -> bool;
    fn get(&self, key: &QueuedKey) -> Option<u64>;
    fn replace(&mut self, key: &QueuedKey, value: u64) -> bool;
    fn remove(&mut self, key: &QueuedKey);
}

#[inline(always)]
pub(crate) fn queued_value(queuer: u32, pending: u32) -> u64 {
    u64::from(queuer) | (u64::from(pending) << 32)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Queued {
    Recorded,
    /// No request pending at this place is measured until all of them have issued.
    Ambiguous,
    Failed,
}

#[inline(always)]
pub(crate) fn record_queued<M: QueuedRequests>(
    requests: &mut M,
    key: &QueuedKey,
    queuer: u32,
) -> Queued {
    if requests.insert_new(key, queued_value(queuer, 1)) {
        return Queued::Recorded;
    }
    let Some(value) = requests.get(key) else {
        return Queued::Failed;
    };
    let pending = ((value >> 32) as u32).saturating_add(1);
    if requests.replace(key, queued_value(AMBIGUOUS_QUEUER, pending)) {
        Queued::Ambiguous
    } else {
        // The older entry names one submitter for two requests.
        requests.remove(key);
        Queued::Failed
    }
}

/// One request leaves its place, issued or merged away. An ambiguous place stays so while any
/// request is still pending there: the first to leave may not be the first that was queued.
#[inline(always)]
pub(crate) fn take_queued<M: QueuedRequests>(requests: &mut M, key: &QueuedKey) -> Option<u32> {
    let value = requests.get(key)?;
    let pending = (value >> 32) as u32;
    if pending <= 1 {
        requests.remove(key);
        return Some(value as u32);
    }
    // A refused update leaves the count high, so the place stays ambiguous.
    let _ = requests.replace(key, queued_value(AMBIGUOUS_QUEUER, pending - 1));
    Some(AMBIGUOUS_QUEUER)
}

/// Requests in flight under one fallback key, which names a place, a size and flags, not a request.
/// A start is kept only while its request is the only one in flight under the key.
pub(crate) trait InFlight {
    type Start;
    fn start(&self, key: u64) -> Option<Self::Start>;
    fn put_start(&mut self, key: u64, start: Self::Start) -> bool;
    fn drop_start(&mut self, key: u64);
    /// Requests in flight that no start stands for.
    fn others(&self, key: u64) -> u32;
    /// Zero forgets the key.
    fn set_others(&mut self, key: u64, others: u32) -> bool;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Issued {
    Tracked,
    /// Not a measured request, and no measured one was lost to it.
    Untracked,
    /// A measured request was excluded, because which completion is its own cannot be told.
    Collided,
    Failed,
}

/// An issue under `key`; `start` is given for a request that would be measured.
#[inline(always)]
pub(crate) fn issue_in_flight<M: InFlight>(
    requests: &mut M,
    key: u64,
    start: Option<M::Start>,
) -> Issued {
    let tracked = requests.start(key).is_some();
    let others = requests.others(key);
    if !tracked && others == 0 {
        let (kept, outcome) = match start {
            Some(start) => (requests.put_start(key, start), Issued::Tracked),
            None => (requests.set_others(key, 1), Issued::Untracked),
        };
        return if kept { outcome } else { Issued::Failed };
    }
    if tracked {
        requests.drop_start(key);
    }
    let lost = tracked || start.is_some();
    if !requests.set_others(key, others.saturating_add(1 + u32::from(tracked))) {
        Issued::Failed
    } else if lost {
        Issued::Collided
    } else {
        Issued::Untracked
    }
}

/// A completion under `key`: the start it ends, if there is exactly one it can be.
#[inline(always)]
pub(crate) fn complete_in_flight<M: InFlight>(requests: &mut M, key: u64) -> Option<M::Start> {
    if let Some(start) = requests.start(key) {
        requests.drop_start(key);
        return Some(start);
    }
    let others = requests.others(key);
    if others > 0 {
        let _ = requests.set_others(key, others - 1);
    }
    None
}

/// The thread a request issue is measured for: the one that submitted it, if that is a target
/// thread. A request with no record of its submitter is not measured.
#[inline(always)]
pub(crate) fn measured_thread(queuer: Option<u32>) -> Option<u32> {
    match queuer {
        Some(FOREIGN_QUEUER | AMBIGUOUS_QUEUER) | None => None,
        Some(tid) => Some(tid),
    }
}

/// The flags string as far as its terminator. The kernel writes nothing after it, so those bytes
/// of a tracepoint record are left over from earlier records and differ from issue to completion.
#[inline(always)]
pub(crate) fn terminated_rwbs(raw: [u8; 8]) -> [u8; 8] {
    let mut flags = [0u8; 8];
    let mut ended = false;
    let mut index = 0;
    while index < flags.len() {
        ended |= raw[index] == 0;
        if !ended {
            flags[index] = raw[index];
        }
        index += 1;
    }
    flags
}
