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
static ARTIFACT_READS: std::sync::LazyLock<std::sync::Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(2)));

/// Run `job` on the blocking pool under one permit of `limit`. The permit moves into the job, so it is released when
/// the read has actually finished: a request that is cancelled or dropped meanwhile cannot free it while the read is
/// still holding its memory, and new requests cannot start more reads than the limit allows.
#[cfg(test)]
async fn bounded_blocking<T: Send + 'static>(
    limit: &std::sync::Arc<tokio::sync::Semaphore>,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<T, axum::http::StatusCode> {
    bounded_blocking_held(limit, job)
        .await
        .map(|(value, _permit)| value)
}

/// As `bounded_blocking`, but the permit is handed back with the result so the caller can keep it for as long as the
/// result's memory is still alive.
async fn bounded_blocking_held<T: Send + 'static>(
    limit: &std::sync::Arc<tokio::sync::Semaphore>,
    job: impl FnOnce() -> T + Send + 'static,
) -> Result<(T, tokio::sync::OwnedSemaphorePermit), axum::http::StatusCode> {
    use axum::http::StatusCode;
    let permit = limit
        .clone()
        .acquire_owned()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    tokio::task::spawn_blocking(move || {
        let value = job();
        (value, permit)
    })
    .await
    .map_err(|error| {
        log::warn!("blocking artifact job failed: {error}");
        StatusCode::INTERNAL_SERVER_ERROR
    })
}

/// A run artifact: a regular file of bounded size, reached through no symlink below the runs root.
/// The artifact's bytes and the read permit that accounts for them, kept until the response has been sent or dropped.
pub(crate) struct ArtifactBody {
    data: Option<axum::body::Bytes>,
}

/// The bytes and the permit that accounts for them. The permit is released when the last handle on the bytes is
/// dropped, wherever the server handed them, not when this body is (A48-09).
struct Held {
    data: Vec<u8>,
    _permit: tokio::sync::OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.data
    }
}

impl ArtifactBody {
    fn new(data: Vec<u8>, permit: tokio::sync::OwnedSemaphorePermit) -> Self {
        Self {
            data: Some(axum::body::Bytes::from_owner(Held {
                data,
                _permit: permit,
            })),
        }
    }
}

impl futures_util::Stream for ArtifactBody {
    type Item = Result<axum::body::Bytes, std::convert::Infallible>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::task::Poll::Ready(self.data.take().map(Ok))
    }
}

impl axum::response::IntoResponse for ArtifactBody {
    fn into_response(self) -> axum::response::Response {
        axum::body::Body::from_stream(self).into_response()
    }
}

pub(crate) async fn read_run_artifact(
    runs_dir: &std::path::Path,
    id: &str,
    name: &str,
) -> Result<ArtifactBody, axum::http::StatusCode> {
    let name = name.to_owned();
    let runs_dir = runs_dir.to_owned();
    let id = id.to_owned();
    let (read, permit) = bounded_blocking_held(&ARTIFACT_READS, move || {
        read_confined(&runs_dir, &id, &name, MAX_ARTIFACT_BYTES)
    })
    .await?;
    Ok(ArtifactBody::new(read?, permit))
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

#[cfg(test)]
mod permit_tests {
    use std::sync::{Arc, mpsc};

    use tokio::sync::Semaphore;

    use super::bounded_blocking;

    #[tokio::test]
    async fn a_cancelled_request_does_not_free_the_permit_of_a_read_still_running() {
        let limit = Arc::new(Semaphore::new(1));
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let task = tokio::spawn({
            let limit = limit.clone();
            async move {
                bounded_blocking(&limit, move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                })
                .await
            }
        });
        tokio::task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        task.abort();
        let _ = task.await;
        assert_eq!(limit.available_permits(), 0, "the read is still running");
        // A second request cannot start while the first read holds the only permit.
        let second = tokio::time::timeout(
            std::time::Duration::from_millis(100),
            bounded_blocking(&limit, || ()),
        )
        .await;
        assert!(second.is_err(), "no new read may start past the limit");
        release_tx.send(()).unwrap();
        let ok = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            bounded_blocking(&limit, || 7),
        )
        .await
        .unwrap();
        assert_eq!(ok, Ok(7));
        assert_eq!(limit.available_permits(), 1);
    }

    /// The permit accounts for the bytes, so it outlives the read and is released only when the response body is dropped.
    #[tokio::test]
    async fn the_read_permit_is_held_until_the_response_body_is_dropped() {
        use super::{ArtifactBody, bounded_blocking_held};
        let limit = Arc::new(Semaphore::new(1));
        let (bytes, permit) = bounded_blocking_held(&limit, || vec![1_u8, 2, 3])
            .await
            .unwrap();
        let body = ArtifactBody::new(bytes, permit);
        assert_eq!(
            limit.available_permits(),
            0,
            "the body still holds its bytes"
        );
        let second = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            limit.clone().acquire_owned(),
        )
        .await;
        assert!(second.is_err(), "no further read while a body is alive");
        drop(body);
        assert_eq!(limit.available_permits(), 1);
    }

    /// A server may keep the bytes it was handed after the body is gone; the permit goes on accounting for them until the
    /// last handle is dropped (A48-09).
    #[tokio::test]
    async fn bytes_kept_after_the_body_is_dropped_keep_the_permit() {
        use futures_util::StreamExt;

        use super::{ArtifactBody, bounded_blocking_held};
        let limit = Arc::new(Semaphore::new(1));
        let (bytes, permit) = bounded_blocking_held(&limit, || vec![7_u8; 64])
            .await
            .unwrap();
        let mut body = ArtifactBody::new(bytes, permit);
        let kept = body.next().await.unwrap().unwrap();
        assert!(body.next().await.is_none());
        drop(body);
        assert_eq!(
            limit.available_permits(),
            0,
            "the retained bytes are still live"
        );
        let second = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            limit.clone().acquire_owned(),
        )
        .await;
        assert!(
            second.is_err(),
            "another read started while the first bytes are retained"
        );
        assert_eq!(kept.len(), 64);
        drop(kept);
        assert_eq!(limit.available_permits(), 1);
    }

    #[tokio::test]
    async fn a_panicking_job_releases_its_permit_once() {
        let limit = Arc::new(Semaphore::new(1));
        let result = bounded_blocking(&limit, || -> u8 { panic!("read failed") }).await;
        assert!(result.is_err());
        assert_eq!(limit.available_permits(), 1);
    }
}
