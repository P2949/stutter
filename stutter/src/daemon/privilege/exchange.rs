//! Digest-bound prepared transaction exchange and timeout.
use super::*;

const COMMIT_WRITE_TIMEOUT: Duration = Duration::from_secs(30);

static COMMIT_TIMEOUT_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(15_000);

pub(super) fn commit_timeout() -> Duration {
    Duration::from_millis(COMMIT_TIMEOUT_MS.load(std::sync::atomic::Ordering::Relaxed))
}

/// How long a prepared apply waits for the controller's commit; tests shorten it.
#[cfg(test)]
pub(crate) fn set_commit_timeout_for_tests(timeout: Duration) {
    COMMIT_TIMEOUT_MS.store(
        u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        std::sync::atomic::Ordering::Relaxed,
    );
}

/// One two-phase exchange on a connection: send `Prepared`, then wait for exactly one
/// `CommitPrepared`. Anything else (abort, wrong digest, silence, a closed connection) aborts the
/// apply before the first mutable write.
pub(super) struct CommitExchange<'a> {
    stream: &'a UnixStream,
    timeout: Duration,
}

impl<'a> CommitExchange<'a> {
    pub(super) fn new(stream: &'a UnixStream, timeout: Duration) -> Self {
        Self { stream, timeout }
    }

    pub(super) fn prepare_and_wait(&mut self, token: &RollbackToken) -> anyhow::Result<()> {
        let digest = rollback_snapshot_digest(token);
        let prepared = PrivilegedWorkerResponse::Prepared {
            rollback: token.clone(),
            snapshot_digest: digest.clone(),
        };
        super::worker_protocol::write_frame(
            self.stream,
            &prepared,
            Instant::now() + COMMIT_WRITE_TIMEOUT,
        )?;
        let deadline = Instant::now() + self.timeout;
        let read: anyhow::Result<PrivilegedWorkerRequest> =
            super::worker_protocol::read_frame(self.stream, deadline);
        match read {
            Ok(request) => match request {
                PrivilegedWorkerRequest::CommitPrepared {
                    commit: true,
                    snapshot_digest,
                } if snapshot_digest == digest => Ok(()),
                PrivilegedWorkerRequest::CommitPrepared { commit: true, .. } => {
                    Err(PrivilegedWorkerError::CommitRejected {
                        reason: "the commit names a different snapshot than the one prepared"
                            .to_owned(),
                    }
                    .into())
                }
                PrivilegedWorkerRequest::CommitPrepared { commit: false, .. } => {
                    Err(PrivilegedWorkerError::CommitRejected {
                        reason: "the controller aborted the prepared apply".to_owned(),
                    }
                    .into())
                }
                _ => Err(PrivilegedWorkerError::CommitRejected {
                    reason: "the answer to the prepare was not a commit".to_owned(),
                }
                .into()),
            },
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::TimedOut) =>
            {
                Err(PrivilegedWorkerError::CommitExpired {
                    timeout_ms: self.timeout.as_millis(),
                }
                .into())
            }
            Err(error) => Err(error),
        }
    }
}
