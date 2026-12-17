//! Production enforcement of the platform-health disposition for CPU-pressure experiments (A47-01). The classifier only
//! reports a disposition; this is the gate every load-creating path asks before it starts any CPU pressure. It fails
//! closed: an unreadable journal, an unqualified probe, or a recurring or severe machine-check history withholds
//! pressure; with an owner review, every retained record must be listed in it. The review is read-only here, never written.

use std::path::Path;

use super::{
    gpu_health::{GpuGuard, GpuResetProbe, read_trusted},
    gpu_journal_probe::JournalGpuResetProbe,
    machine_check::{Baseline, CURRENT_WINDOW_SECONDS},
};

/// The owner's reviewed machine-check baseline, in the guard's private state directory.
pub const BASELINE_FILE: &str = "platform-machine-check-baseline.json";
const MAX_BASELINE_BYTES: u64 = 64 * 1024;

/// `Ok(None)` when there is no review. A review that is there but cannot be trusted or read is `Err`: it may record
/// history the journal no longer holds, so it must not be taken for none.
fn read_baseline(state_dir: &Path) -> Result<Option<Baseline>, ()> {
    let path = state_dir.join(BASELINE_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        _ => read_trusted(&path, MAX_BASELINE_BYTES)
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .map(Some)
            .ok_or(()),
    }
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
        let withheld = match (read_baseline(&self.state_dir), self.probe.machine_checks()) {
            (Ok(baseline), Some(checks)) => {
                checks.withholds_cpu_pressure(baseline.as_ref(), now_unix())
            }
            _ => true,
        };
        self.pressure_cache = Some((std::time::Instant::now(), withheld));
        withheld
    }
}

/// Why a tool without guard state may not create CPU load on this host, or `None` when it may. It has no reviewed
/// baseline, so it is stricter than the resident service: the same bounded, qualified journal reader must show that the
/// journal reaches back over the recurrence window and holds no recurring, severe or unreadable machine-check record.
pub fn cpu_pressure_refusal_on_host(journalctl: &Path) -> Option<&'static str> {
    match JournalGpuResetProbe::trusted(journalctl.to_path_buf()) {
        Ok(mut probe) => refusal(&mut probe, now_unix()),
        Err(_) => Some("there is no trusted journalctl to read the machine-check history with"),
    }
}

fn refusal(probe: &mut JournalGpuResetProbe, now_unix: u64) -> Option<&'static str> {
    if probe
        .covers(now_unix.saturating_sub(CURRENT_WINDOW_SECONDS))
        .is_err()
    {
        return Some("the kernel journal does not cover the recurrence window");
    }
    match probe.machine_checks() {
        None => Some("the machine-check history cannot be read"),
        Some(checks) if checks.withholds_cpu_pressure(None, now_unix) => Some(
            "the kernel journal holds a recurring, severe or unrecognized machine-check record",
        ),
        Some(_) => None,
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
#[path = "platform_pressure_tests.rs"]
mod tests;
