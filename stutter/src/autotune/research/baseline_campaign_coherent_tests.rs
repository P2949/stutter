//! A stand-in game that stamps its attempts on the campaign's own clock, as the real runtime does, so the resident
//! observer's windows lie inside the attempts they observed.

use std::sync::{Arc, atomic::AtomicU64};

thread_local! {
    /// Whether the stand-in game stamps its attempts on the campaign's own clock.
    pub(crate) static COHERENT_ATTEMPTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The campaign's shared clock.
    pub(crate) static ATTEMPT_CLOCK: std::cell::RefCell<Option<Arc<AtomicU64>>> =
        const { std::cell::RefCell::new(None) };
    /// The clock's reading at the stand-in's last launch.
    static LAUNCH_NOW: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn enabled() -> bool {
    COHERENT_ATTEMPTS.with(std::cell::Cell::get)
}

/// The campaign's own clock as it reads now (zero when the campaign has none shared).
fn clock_now() -> u64 {
    ATTEMPT_CLOCK.with(|slot| {
        slot.borrow()
            .as_ref()
            .map_or(0, |clock| clock.load(std::sync::atomic::Ordering::SeqCst))
    })
}

/// A launch happened now.
pub(super) fn launched() {
    LAUNCH_NOW.with(|now| now.set(clock_now()));
}

/// The attempt's start in nanoseconds on the campaign's clock, when the fixture is coherent.
pub(super) fn started_nanos() -> Option<u128> {
    enabled().then(|| u128::from(LAUNCH_NOW.with(std::cell::Cell::get)) * 1_000_000_000)
}

/// The attempt's completion in nanoseconds on the campaign's clock, when the fixture is coherent.
pub(super) fn completed_nanos() -> Option<u128> {
    enabled().then(|| u128::from(clock_now()) * 1_000_000_000)
}
