//! The gate every xtask tool that creates CPU load passes before it starts any (A47-01). The resident service enforces the
//! platform-health disposition itself; these operator tools have no guard state, so they answer the same question from the
//! kernel's machine-check history alone and are stricter: no reviewed baseline lifts it here. The reading, its bounds and
//! its fail-closed rules live with the resident probe.
use std::path::Path;

use anyhow::bail;

/// Fixed system locations, never `PATH`.
const JOURNALCTL: [&str; 2] = [
    "/run/current-system/sw/bin/journalctl",
    "/usr/bin/journalctl",
];

/// Refuse unless the machine-check history permits CPU-pressure work.
pub fn require_cpu_pressure_allowed(tool: &str) -> anyhow::Result<()> {
    // Unit tests of the load generators run on whatever host runs them; the reader and its rules are tested in `stutter`.
    if cfg!(test) {
        return Ok(());
    }
    let journalctl = JOURNALCTL
        .iter()
        .map(Path::new)
        .find(|path| path.exists())
        .unwrap_or(Path::new(JOURNALCTL[0]));
    if let Some(reason) = stutter::api::autotune::research::cpu_pressure_refusal_on_host(journalctl)
    {
        bail!(
            "{tool} creates CPU load and is withheld: {reason}. Only the owner lifts this; it is not lifted here"
        );
    }
    Ok(())
}
