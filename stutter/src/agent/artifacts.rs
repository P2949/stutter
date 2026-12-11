//! Agent artifact allowlist and validation boundary.

pub(crate) const AGENT_ARTIFACT_ALLOWLIST: &[&str] = &[
    "metadata.json",
    "session.json",
    "interval.json",
    "spike_events.json",
    "tree_events.json",
    "irq_events.json",
    "gpu_samples.json",
    "frame_correlation.json",
    "frame_events.json",
    "migration_events.json",
    "cpu_freq_samples.json",
    "io_events.json",
    "scx_events.json",
    "runtime_slices.json",
    "foreground_events.json",
];

/// The largest artifact served; a larger file is refused, never truncated.
const MAX_ARTIFACT_BYTES: u64 = 256 * 1024 * 1024;

/// Whole artifacts are held in memory, so few are read at once.
static ARTIFACT_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// A run artifact: a regular file of bounded size, reached through no symlink below the runs root.
pub(crate) async fn read_run_artifact(
    runs_dir: &std::path::Path,
    id: &str,
    name: &str,
) -> Result<Vec<u8>, axum::http::StatusCode> {
    use axum::http::StatusCode;
    let _permit = ARTIFACT_READS
        .acquire()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let dir = runs_dir.join(id);
    let name = name.to_owned();
    let runs_dir = runs_dir.to_owned();
    let id = id.to_owned();
    tokio::task::spawn_blocking(move || read_confined(&runs_dir, &id, &name, MAX_ARTIFACT_BYTES))
        .await
        .map_err(|error| {
            log::warn!("artifact read of {} failed: {error}", dir.display());
            StatusCode::INTERNAL_SERVER_ERROR
        })?
}

fn read_confined(
    runs_dir: &std::path::Path,
    id: &str,
    name: &str,
    max: u64,
) -> Result<Vec<u8>, axum::http::StatusCode> {
    use std::{io::Read, os::fd::AsFd};

    use axum::http::StatusCode;
    let refused = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::FORBIDDEN,
    };
    // The configured root may itself be reached through a link; nothing beneath it may.
    let root = std::fs::canonicalize(runs_dir).map_err(refused)?;
    let dir = crate::syscall::open_dir_no_symlinks(&root.join(id)).map_err(refused)?;
    let file = crate::syscall::openat_nofollow(dir.as_fd(), name).map_err(refused)?;
    let meta = file.metadata().map_err(refused)?;
    if !meta.is_file() {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut data = Vec::new();
    file.take(max + 1).read_to_end(&mut data).map_err(refused)?;
    if data.len() as u64 > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::read_confined;

    #[test]
    fn links_and_oversize_files_are_refused() {
        let root = std::env::temp_dir().join(format!("stutter-artifacts-{}", std::process::id()));
        std::fs::remove_dir_all(&root).ok();
        std::fs::create_dir_all(root.join("runs/run")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("outside/session.json"), b"secret").unwrap();
        std::fs::write(root.join("runs/run/metadata.json"), b"12345").unwrap();
        std::os::unix::fs::symlink(
            root.join("outside/session.json"),
            root.join("runs/run/session.json"),
        )
        .unwrap();
        std::os::unix::fs::symlink(root.join("outside"), root.join("runs/linked")).unwrap();
        let runs = root.join("runs");

        assert_eq!(
            read_confined(&runs, "run", "metadata.json", 5).unwrap(),
            b"12345"
        );
        for (id, name, max, status) in [
            ("run", "metadata.json", 4, StatusCode::PAYLOAD_TOO_LARGE),
            ("run", "session.json", 64, StatusCode::FORBIDDEN),
            ("linked", "session.json", 64, StatusCode::FORBIDDEN),
            ("run", "absent.json", 64, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                read_confined(&runs, id, name, max),
                Err(status),
                "{id}/{name}"
            );
        }
        std::fs::remove_dir_all(root).ok();
    }
}
