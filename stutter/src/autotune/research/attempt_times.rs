//! When each attempt ran, in UTC and monotonic time (PLAN 7.1), whatever its outcome: a failed attempt has no evidence
//! to carry its times. Written beside the attempt's dispatch records when it is sealed; descriptive, and no verdict
//! reads it.

use std::{fs::File, os::fd::AsFd, time::Instant};

use serde_json::json;

pub const FILE: &str = "attempt-times.json";

/// Milliseconds since boot as the kernel reports them; `None` where `/proc/uptime` cannot be read.
fn uptime_ms() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/uptime").ok()?;
    let seconds: f64 = text.split_whitespace().next()?.parse().ok()?;
    Some((seconds * 1_000.0) as u64)
}

/// Record the attempt directory `dir` of the study under `root`, started at `started_unix` and sealed at `sealed_unix`. An attempt
/// that never got a directory (refused before arming) has none to hold it.
pub fn record(root: &File, dir: &str, started_unix: u64, started: Instant, sealed_unix: u64) {
    let Ok(dir) = crate::syscall::openat_dir_nofollow(root.as_fd(), dir) else {
        return;
    };
    let times = json!({
        "schema": 1,
        "started_unix": started_unix,
        "sealed_unix": sealed_unix,
        "monotonic_elapsed_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "sealed_uptime_ms": uptime_ms(),
    });
    let written = serde_json::to_vec(&times)
        .map_err(anyhow::Error::from)
        .and_then(|bytes| super::super::report_store::write_new(&File::from(dir), FILE, &bytes));
    if let Err(error) = written {
        log::warn!("attempt times not recorded: {error:#}");
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn an_attempts_times_are_written_once_beside_its_records() {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let attempt = root.path().join("0003");
        std::fs::create_dir(&attempt).unwrap();
        std::fs::set_permissions(&attempt, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = File::open(root.path()).unwrap();
        record(&dir, "0003", 100, Instant::now(), 160);
        record(&dir, "0003", 999, Instant::now(), 999);
        record(&dir, "0004", 100, Instant::now(), 160);
        let written: serde_json::Value =
            serde_json::from_slice(&std::fs::read(attempt.join(FILE)).unwrap()).unwrap();
        assert_eq!(
            (
                written["started_unix"].as_u64(),
                written["sealed_unix"].as_u64()
            ),
            (Some(100), Some(160))
        );
        assert!(written["monotonic_elapsed_ms"].is_u64() && written["sealed_uptime_ms"].is_u64());
        assert!(!root.path().join("0004").exists());
    }
}
