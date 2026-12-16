//! The gate every xtask tool that creates CPU load passes before it starts any (A47-01). The resident service enforces the
//! platform-health disposition itself; these operator tools have no guard state, so they answer the same question from the
//! kernel's machine-check history alone and are stricter: no reviewed baseline lifts it here. An unreadable journal withholds.
use std::process::Command;

use anyhow::{bail, ensure};

/// Refuse unless the machine-check history permits CPU-pressure work.
pub fn require_cpu_pressure_allowed(tool: &str) -> anyhow::Result<()> {
    // Unit tests of the load generators run on whatever host runs them; the gate itself is tested through `decide`.
    if cfg!(test) {
        return Ok(());
    }
    let output = Command::new("journalctl")
        .args([
            "-k",
            "-b",
            "all",
            "--no-pager",
            "-o",
            "short-unix",
            "-g",
            "mce: \\[Hardware Error\\]: CPU",
        ])
        .output();
    let (code, stdout) = match output {
        Ok(output) => (output.status.code(), output.stdout),
        Err(error) => bail!(
            "{tool} creates CPU load and is withheld: the machine-check history cannot be read ({error})"
        ),
    };
    decide(tool, code, &String::from_utf8_lossy(&stdout), now_unix())
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// `journalctl -g` exits 0 with matches and 1 with none; anything else is an unreadable history.
pub(crate) fn decide(tool: &str, code: Option<i32>, lines: &str, now: u64) -> anyhow::Result<()> {
    ensure!(
        matches!(code, Some(0 | 1)),
        "{tool} creates CPU load and is withheld: the machine-check history cannot be read (journalctl exit {code:?})"
    );
    ensure!(
        !stutter::api::autotune::research::cpu_pressure_withheld_by_journal(lines, now),
        "{tool} creates CPU load and is withheld: the kernel journal holds a recurring or severe machine-check history. \
         Only the owner lifts this; it is not lifted here"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::decide;

    const LINE: &str = "1797230160.1 h kernel: mce: [Hardware Error]: CPU 3: Machine Check: 0 Bank 0: 9400004000040150";

    #[test]
    fn a_quiet_journal_allows_and_a_recurring_or_unreadable_one_withholds() {
        assert!(decide("t", Some(1), "", 1_800_000_000).is_ok());
        assert!(decide("t", Some(0), &[LINE; 3].join("\n"), 1_800_000_000).is_err());
        assert!(decide("t", Some(2), "", 1_800_000_000).is_err());
        assert!(decide("t", None, "", 1_800_000_000).is_err());
    }
}
