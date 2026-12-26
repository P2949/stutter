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
