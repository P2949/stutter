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

/// The runs root, held open from the first read so that putting another directory at its path cannot redirect later
/// reads. It is opened again only once the held directory has been removed.
#[derive(Clone, Default)]
pub struct RunsPin(std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<std::fs::File>>>>);

impl RunsPin {
    fn root(&self, runs_dir: &std::path::Path) -> std::io::Result<std::sync::Arc<std::fs::File>> {
        use std::os::unix::fs::MetadataExt as _;
        let mut held = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(root) = held.as_ref()
            && root.metadata()?.nlink() > 0
        {
            return Ok(root.clone());
        }
        // The configured root may itself be reached through a link; nothing beneath it may.
        let canonical = std::fs::canonicalize(runs_dir)?;
        let root = std::sync::Arc::new(std::fs::File::from(crate::syscall::open_dir_no_symlinks(
            &canonical,
        )?));
        *held = Some(root.clone());
        Ok(root)
    }
}

/// Whether an opened run directory or artifact can be believed: this account or root owns it and not every account
/// can write it.
fn trusted(owner: u32, mode: u32, euid: u32) -> bool {
    (owner == euid || owner == 0) && mode & 0o002 == 0
}

pub(crate) async fn read_run_artifact(
    pin: &RunsPin,
    runs_dir: &std::path::Path,
    id: &str,
    name: &str,
) -> Result<ArtifactBody, axum::http::StatusCode> {
    let pin = pin.clone();
    let name = name.to_owned();
    let runs_dir = runs_dir.to_owned();
    let id = id.to_owned();
    let (read, permit) = bounded_blocking_held(&ARTIFACT_READS, move || {
        read_confined(&pin, &runs_dir, &id, &name, MAX_ARTIFACT_BYTES)
    })
    .await?;
    Ok(ArtifactBody::new(read?, permit))
}

/// `id` and `name` are single path components: the handlers validate both before calling.
fn read_confined(
    pin: &RunsPin,
    runs_dir: &std::path::Path,
    id: &str,
    name: &str,
    max: u64,
) -> Result<Vec<u8>, axum::http::StatusCode> {
    use std::{
        io::Read,
        os::{fd::AsFd, unix::fs::MetadataExt as _},
    };

    use axum::http::StatusCode;
    let refused = |error: std::io::Error| match error.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::FORBIDDEN,
    };
    let euid = crate::syscall::geteuid();
    let root = pin.root(runs_dir).map_err(refused)?;
    let dir = crate::syscall::openat_nofollow(root.as_fd(), id).map_err(refused)?;
    let meta = dir.metadata().map_err(refused)?;
    if !meta.is_dir() || !trusted(meta.uid(), meta.mode(), euid) {
        return Err(StatusCode::FORBIDDEN);
    }
    let file = crate::syscall::openat_nofollow(dir.as_fd(), name).map_err(refused)?;
    let meta = file.metadata().map_err(refused)?;
    // A second name for the file means something outside the run can rewrite or has planted it.
    if !meta.is_file() || meta.nlink() != 1 || !trusted(meta.uid(), meta.mode(), euid) {
        return Err(StatusCode::FORBIDDEN);
    }
    if meta.len() > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut data = Vec::new();
    // The limit holds on the read too: the file may grow after it was measured.
    file.take(max + 1).read_to_end(&mut data).map_err(refused)?;
    if data.len() as u64 > max {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;

    use super::{RunsPin, read_confined, read_run_artifact, trusted};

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
            read_confined(&RunsPin::default(), &runs, "run", "metadata.json", 5).unwrap(),
            b"12345"
        );
        for (id, name, max, status) in [
            ("run", "metadata.json", 4, StatusCode::PAYLOAD_TOO_LARGE),
            ("run", "session.json", 64, StatusCode::FORBIDDEN),
            ("linked", "session.json", 64, StatusCode::FORBIDDEN),
            ("run", "absent.json", 64, StatusCode::NOT_FOUND),
        ] {
            assert_eq!(
                read_confined(&RunsPin::default(), &runs, id, name, max),
                Err(status),
                "{id}/{name}"
            );
        }
        std::fs::remove_dir_all(root).ok();
    }

    /// A run directory holding `metadata.json`, under a root of its own.
    fn one_run(content: &[u8]) -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let runs = root.path().join("runs");
        std::fs::create_dir_all(runs.join("run")).unwrap();
        std::fs::write(runs.join("run/metadata.json"), content).unwrap();
        (root, runs)
    }

    fn read(pin: &RunsPin, runs: &std::path::Path) -> Result<Vec<u8>, StatusCode> {
        read_confined(pin, runs, "run", "metadata.json", 64)
    }

    #[test]
    fn a_file_or_run_that_others_can_write_or_that_has_a_second_name_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &std::path::Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let (root, runs) = one_run(b"12345");
        let file = runs.join("run/metadata.json");
        let pin = RunsPin::default();
        mode(&file, 0o646);
        assert_eq!(read(&pin, &runs), Err(StatusCode::FORBIDDEN), "file");
        mode(&file, 0o644);
        mode(&runs.join("run"), 0o757);
        assert_eq!(read(&pin, &runs), Err(StatusCode::FORBIDDEN), "run");
        mode(&runs.join("run"), 0o755);
        assert_eq!(read(&pin, &runs).unwrap(), b"12345");
        std::fs::hard_link(&file, root.path().join("second-name")).unwrap();
        assert_eq!(read(&pin, &runs), Err(StatusCode::FORBIDDEN), "link");
    }

    #[test]
    fn only_this_account_or_root_is_believed_as_owner() {
        assert!(trusted(1000, 0o100_644, 1000));
        assert!(trusted(0, 0o100_644, 1000));
        assert!(!trusted(1001, 0o100_644, 1000));
        assert!(!trusted(1000, 0o100_666, 1000));
    }

    #[test]
    fn a_sparse_file_past_the_limit_is_refused_by_its_size() {
        let (_root, runs) = one_run(b"");
        let file = std::fs::File::options()
            .write(true)
            .open(runs.join("run/metadata.json"))
            .unwrap();
        file.set_len(1 << 40).unwrap();
        assert_eq!(
            read(&RunsPin::default(), &runs),
            Err(StatusCode::PAYLOAD_TOO_LARGE)
        );
    }

    #[test]
    fn a_directory_put_in_place_of_the_runs_root_is_not_read() {
        let (root, runs) = one_run(b"first");
        let pin = RunsPin::default();
        assert_eq!(read(&pin, &runs).unwrap(), b"first");
        let aside = root.path().join("aside");
        std::fs::rename(&runs, &aside).unwrap();
        std::fs::create_dir_all(runs.join("run")).unwrap();
        std::fs::write(runs.join("run/metadata.json"), b"other").unwrap();
        assert_eq!(read(&pin, &runs).unwrap(), b"first");
        // Once the pinned directory is gone the path is the only root left.
        std::fs::remove_dir_all(&aside).unwrap();
        assert_eq!(read(&pin, &runs).unwrap(), b"other");
    }

    #[tokio::test]
    async fn many_readers_wait_until_an_earlier_body_is_dropped() {
        let (_root, runs) = one_run(b"12345");
        let pin = RunsPin::default();
        let one = || read_run_artifact(&pin, &runs, "run", "metadata.json");
        let first = one().await.unwrap();
        let _second = one().await.unwrap();
        let soon = std::time::Duration::from_millis(100);
        assert!(tokio::time::timeout(soon, one()).await.is_err());
        drop(first);
        let later = std::time::Duration::from_secs(5);
        assert!(tokio::time::timeout(later, one()).await.unwrap().is_ok());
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
