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

/// Returned for a request whose submitter cannot be told from that of another.
pub(crate) const AMBIGUOUS_QUEUER: u32 = u32::MAX;

/// Places and fallback keys where two requests have been, or may have been, at once. A kernel tracepoint names a
/// place and not a request, so nothing there can be credited to a thread again. Entries are never removed or evicted.
pub(crate) trait Contested {
    /// False when it could not be recorded.
    fn mark(&mut self, key: u64) -> bool;
    fn marked(&self, key: u64) -> bool;
    /// A mark was lost: nothing can be vouched for until the programs are loaded again.
    fn lose_track(&mut self);
    fn lost_track(&self) -> bool;
}

#[inline(always)]
fn contest<M: Contested>(requests: &mut M, key: u64) -> bool {
    let kept = requests.mark(key);
    if !kept {
        requests.lose_track();
    }
    kept
}

#[inline(always)]
fn contested<M: Contested>(requests: &M, key: u64) -> bool {
    requests.lost_track() || requests.marked(key)
}

/// Where a queued request starts. Two disks number their sectors independently, so the sector
/// alone does not name a request. Every block tracepoint names the whole disk and the sector on it.
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct QueuedKey {
    pub sector: u64,
    pub disk: u32,
    /// Always zero: the kernel hashes every byte of a map key.
    pub pad: u32,
}

#[inline(always)]
pub(crate) fn queued_key(sector: u64, disk: u32) -> QueuedKey {
    QueuedKey {
        sector,
        disk,
        pad: 0,
    }
}

#[inline(always)]
fn place(sector: u64, disk: u32) -> u64 {
    block_request_key(sector, disk, 0, 0)
}

/// The map of queued submitters. It must never evict: a record that disappears leaves its request to take
/// whatever is recorded at its place next.
pub(crate) trait QueuedRequests: Contested {
    /// Adds an entry only where there is none.
    fn insert_new(&mut self, key: &QueuedKey, queuer: u32) -> bool;
    fn get(&self, key: &QueuedKey) -> Option<u32>;
    fn remove(&mut self, key: &QueuedKey);
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Queued {
    Recorded,
    /// Nothing at this place is measured again.
    Ambiguous,
    /// The record could not be stored; its place is contested, or everything is if that could not be stored either.
    Failed,
}

/// A request is either recorded here or has contested its place before it can issue. That is what
/// lets a record found at issue be trusted.
#[inline(always)]
pub(crate) fn record_queued<M: QueuedRequests>(
    requests: &mut M,
    key: &QueuedKey,
    queuer: u32,
) -> Queued {
    if requests.insert_new(key, queuer) {
        return Queued::Recorded;
    }
    let shared = requests.get(key).is_some();
    if contest(requests, place(key.sector, key.disk)) && shared {
        Queued::Ambiguous
    } else {
        Queued::Failed
    }
}

/// A request allocated for a bio. One without sectors only carries a flush, which the flush machinery issues as a
/// request of its own: a record for it would stay, and stand in the way of the next request at its sector.
#[inline(always)]
pub(crate) fn record_allocated<M: QueuedRequests>(
    requests: &mut M,
    key: &QueuedKey,
    nr_sector: u32,
    queuer: u32,
) -> Option<Queued> {
    (nr_sector != 0).then(|| record_queued(requests, key, queuer))
}

/// A bio of `nr_sector` sectors merged in front of a request: the request now starts at the bio's `sector`, and what
/// was recorded at its old start moves there. Without a record the new place is taken for no thread, so that the
/// request cannot take one that was left there.
#[inline(always)]
pub(crate) fn front_merged<M: QueuedRequests>(
    requests: &mut M,
    disk: u32,
    sector: u64,
    nr_sector: u32,
) -> Queued {
    let old = queued_key(sector.wrapping_add(u64::from(nr_sector)), disk);
    let queuer = match take_queued(requests, &old) {
        Some(queuer) => queuer,
        None => FOREIGN_QUEUER,
    };
    record_queued(requests, &queued_key(sector, disk), queuer)
}

/// A request put back to issue again. It is pending at its place with no submitter to measure, so that its second
/// issue cannot take what a request allocated there since recorded. The start its first issue left under a fallback
/// key is dropped, or the second would meet it there and contest the key.
#[inline(always)]
pub(crate) fn requeued<Q: QueuedRequests, F: InFlight>(
    queued: &mut Q,
    flight: &mut F,
    key: &QueuedKey,
    nr_sector: u32,
    fallback_key: Option<u64>,
) -> Option<Queued> {
    if let Some(fallback_key) = fallback_key {
        // With no start there it was put back before it was ever issued, and the record at its place is its own.
        if flight.start(fallback_key).is_none() && queued.get(key).is_some() {
            return None;
        }
        flight.drop_start(fallback_key);
    }
    record_allocated(queued, key, nr_sector, FOREIGN_QUEUER)
}

/// The submitter of a request being issued. A request without sectors, such as a flush, has none, and takes no
/// record from the request whose sector it names.
#[inline(always)]
pub(crate) fn issued_queuer<M: QueuedRequests>(
    requests: &mut M,
    key: &QueuedKey,
    nr_sector: Option<u32>,
) -> Option<u32> {
    if matches!(nr_sector, Some(0)) {
        return None;
    }
    take_queued(requests, key)
}

/// One request leaves its place, issued or merged away.
#[inline(always)]
pub(crate) fn take_queued<M: QueuedRequests>(requests: &mut M, key: &QueuedKey) -> Option<u32> {
    let queuer = requests.get(key)?;
    requests.remove(key);
    if contested(requests, place(key.sector, key.disk)) {
        return Some(AMBIGUOUS_QUEUER);
    }
    Some(queuer)
}

/// A request from issue to completion, on a kernel whose tracepoints carry no request pointer.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct IoStart {
    pub ts: u64,
    /// `FOREIGN_QUEUER` for a request that is not measured: it is recorded so that another cannot pass for it.
    pub tid: u32,
    pub nr_sector: u32,
}

/// Requests in flight under a fallback key, which names a place and flags, not a request. Like the
/// queued records, they must never be evicted.
pub(crate) trait InFlight: Contested {
    /// Adds a start only where there is none.
    fn put_new_start(&mut self, key: u64, start: IoStart) -> bool;
    fn start(&self, key: u64) -> Option<IoStart>;
    fn drop_start(&mut self, key: u64);
}

#[inline(always)]
pub(crate) fn issue_in_flight<M: InFlight>(requests: &mut M, key: u64, start: IoStart) -> bool {
    if requests.put_new_start(key, start) {
        return true;
    }
    // Refused because one is there is a collision the mark records; refused by a full map is a request lost.
    let held = requests.start(key).is_some();
    contest(requests, key) && held
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Completed {
    Measured(IoStart),
    /// A measured request whose completion cannot be told from another's.
    Refused,
    Nothing,
    /// The rest of a partial completion could not be kept.
    Lost,
}

/// A completion of `nr_sector` sectors under `key`. What a partial completion leaves starts further on,
/// under `rest_key`, and its next completion is looked for there. A `failed` completion is never measured: a
/// request can fail without having been issued, and would then name another's start.
///
/// Where the start cannot be followed, what is left of the request at `rest_key` is contested, so that its later
/// completion cannot take the start of a request issued there. A request done in full leaves nothing there: marking
/// it anyway would refuse the next request of a sequential stream, and that one the next.
#[inline(always)]
pub(crate) fn complete_in_flight<M: InFlight>(
    requests: &mut M,
    key: u64,
    nr_sector: u32,
    rest_key: u64,
    failed: bool,
) -> Completed {
    let Some(mut start) = requests.start(key) else {
        // A completion of no sectors, as a flush's, leaves what there was where it was.
        if nr_sector != 0 {
            let _ = contest(requests, rest_key);
        }
        return Completed::Nothing;
    };
    requests.drop_start(key);
    let measured = start.tid != FOREIGN_QUEUER;
    if failed || contested(requests, key) || nr_sector > start.nr_sector {
        // A failed request may never have been issued, and the start taken here another's, still in flight.
        let _ = contest(requests, key);
        if nr_sector < start.nr_sector {
            let _ = contest(requests, rest_key);
        }
        return if measured {
            Completed::Refused
        } else {
            Completed::Nothing
        };
    }
    if nr_sector < start.nr_sector {
        start.nr_sector -= nr_sector;
        return if issue_in_flight(requests, rest_key, start) {
            Completed::Nothing
        } else {
            Completed::Lost
        };
    }
    if measured {
        Completed::Measured(start)
    } else {
        Completed::Nothing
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
