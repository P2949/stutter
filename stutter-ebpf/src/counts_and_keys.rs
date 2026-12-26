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

/// The map of queued submitters, as far as recording one needs it.
pub(crate) trait QueuedRequests {
    /// Adds an entry only where there is none.
    fn insert_new(&mut self, key: &QueuedKey, queuer: u32) -> bool;
    fn holds(&self, key: &QueuedKey) -> bool;
    fn replace(&mut self, key: &QueuedKey, queuer: u32) -> bool;
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Queued {
    Recorded,
    /// The entry now names no thread, so neither request is measured.
    Ambiguous,
    Failed,
}

#[inline(always)]
pub(crate) fn record_queued<M: QueuedRequests>(
    requests: &mut M,
    key: &QueuedKey,
    queuer: u32,
) -> Queued {
    if requests.insert_new(key, queuer) {
        Queued::Recorded
    } else if requests.holds(key) && requests.replace(key, AMBIGUOUS_QUEUER) {
        Queued::Ambiguous
    } else {
        Queued::Failed
    }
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
