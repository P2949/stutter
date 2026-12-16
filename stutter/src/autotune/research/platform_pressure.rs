//! Production enforcement of the platform-health disposition for CPU-pressure experiments (A47-01). The classifier only
//! reports a disposition; this is the gate every load-creating path asks before it starts any CPU pressure. It fails
//! closed: an unreadable journal, an unqualified probe, or a recurring or severe machine-check history withholds
//! pressure unless the owner's reviewed baseline covers every bank. The baseline is read-only here, never written.

use std::path::Path;

use super::{
    gpu_health::{GpuGuard, read_trusted},
    machine_check::Baseline,
};

/// The owner's reviewed machine-check baseline, in the guard's private state directory.
pub const BASELINE_FILE: &str = "platform-machine-check-baseline.json";
const MAX_BASELINE_BYTES: u64 = 64 * 1024;

fn read_baseline(state_dir: &Path) -> Option<Baseline> {
    serde_json::from_slice(&read_trusted(
        &state_dir.join(BASELINE_FILE),
        MAX_BASELINE_BYTES,
    )?)
    .ok()
}

/// The journal search reads every boot, so a decision is reused for this long; an answer of "withheld" is never cached
/// past a fresh read that says otherwise, and an unreadable platform is answered "withheld".
const CACHE_SECONDS: u64 = 30;

impl GpuGuard {
    /// Whether CPU-pressure experiments are withheld right now. True whenever the machine-check evidence cannot be
    /// read: an unknown platform is not a cleared one.
    pub fn cpu_pressure_withheld(&mut self) -> bool {
        if let Some((at, withheld)) = self.pressure_cache
            && at.elapsed().as_secs() < CACHE_SECONDS
        {
            return withheld;
        }
        let baseline = read_baseline(&self.state_dir);
        let withheld = self
            .probe
            .machine_checks()
            .is_none_or(|checks| checks.withholds_cpu_pressure(baseline.as_ref()));
        self.pressure_cache = Some((std::time::Instant::now(), withheld));
        withheld
    }
}

/// Whether CPU-pressure work stays withheld given the kernel's machine-check lines (`journalctl -k -b all -o short-unix`).
/// For tools outside the resident service that create CPU load: they have no guard state, so no reviewed baseline, and a
/// recurring or severe history withholds them. Reading the journal is the caller's job; it must treat an unreadable one as
/// withheld.
pub fn cpu_pressure_withheld_by_journal(machine_check_lines: &str, now_unix: u64) -> bool {
    super::machine_check::classify(machine_check_lines, now_unix).withholds_cpu_pressure(None)
}

#[cfg(test)]
#[path = "platform_pressure_tests.rs"]
mod tests;
