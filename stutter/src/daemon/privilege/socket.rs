//! Unix socket privileged action service client.

use super::*;
use crate::autotune::planning::candidate::CandidateAction;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PREPARED_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const FINAL_REPLY_TIMEOUT: Duration = Duration::from_secs(120);

fn unexpected_response_error(response: PrivilegedWorkerResponse) -> anyhow::Error {
    PrivilegedWorkerError::UnexpectedResponse {
        response: Box::new(response),
    }
    .into()
}

#[derive(Clone, Debug)]
pub struct UnixSocketPrivilegedActionService {
    socket_path: PathBuf,
}

impl UnixSocketPrivilegedActionService {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn call_worker(
        &self,
        request: PrivilegedWorkerRequest,
    ) -> anyhow::Result<PrivilegedWorkerResponse> {
        self.call_worker_within(request, REQUEST_TIMEOUT, FINAL_REPLY_TIMEOUT)
    }

    fn call_worker_within(
        &self,
        request: PrivilegedWorkerRequest,
        request_timeout: Duration,
        reply_timeout: Duration,
    ) -> anyhow::Result<PrivilegedWorkerResponse> {
        let deadline = Instant::now() + request_timeout;
        let stream =
            super::worker_protocol::connect(self.socket_path(), deadline).with_context(|| {
                format!(
                    "failed to connect to privileged worker socket {}",
                    self.socket_path().display()
                )
            })?;
        super::worker_protocol::write_frame(&stream, &request, deadline)?;
        read_response(&stream, self.socket_path(), reply_timeout)
    }

    /// As `outstanding_tokens` for a caller that only states the figure and must not be held by a busy worker:
    /// neither the request nor the reply is waited for longer than `limit`.
    pub fn outstanding_tokens_within(&self, limit: Duration) -> anyhow::Result<usize> {
        match self.call_worker_within(PrivilegedWorkerRequest::FenceStatus, limit, limit)? {
            PrivilegedWorkerResponse::FenceStatus { report } => report
                .outstanding_tokens
                .ok_or_else(|| anyhow::anyhow!("worker did not report an issued-token count")),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    /// Asks the bounded worker to settle every token it issued; returns how many were outstanding.
    pub fn settle_issued_tokens(&self) -> anyhow::Result<usize> {
        match self.call_worker(PrivilegedWorkerRequest::SettleIssuedTokens)? {
            PrivilegedWorkerResponse::Settled { outstanding } => Ok(outstanding),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    /// Restore a root-issued token through the existing rollback request. The worker matches
    /// the exact token in its private ledger and uses its stored plan; this adds no IPC operation.
    pub fn rollback_worker_token(
        &self,
        candidate: CandidateAction,
        token: RollbackToken,
    ) -> anyhow::Result<RollbackResult> {
        <Self as PrivilegedActionService>::rollback(
            self,
            RollbackRequest {
                candidate,
                token,
                policy: crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                    crate::daemon_policy::ActionSource::AutotuneRuntime,
                ),
                context: Default::default(),
            },
        )
    }

    /// Read-only: how many tokens the worker issued and has not restored. A worker that keeps no
    /// ledger, or an older one that omits the count, is an error and never reads as zero.
    pub fn outstanding_tokens(&self) -> anyhow::Result<usize> {
        self.fence_status()?
            .outstanding_tokens
            .ok_or_else(|| anyhow::anyhow!("worker did not report an issued-token count"))
    }

    /// Asks the bounded worker what validation fence it is enforcing right now (read-only).
    pub fn fence_status(&self) -> anyhow::Result<FenceReport> {
        match self.call_worker(PrivilegedWorkerRequest::FenceStatus)? {
            PrivilegedWorkerResponse::FenceStatus { report } => Ok(report),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    pub fn request_shutdown(&self) -> anyhow::Result<()> {
        match self.call_worker(PrivilegedWorkerRequest::Shutdown)? {
            PrivilegedWorkerResponse::Shutdown { .. } => Ok(()),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    #[cfg(test)]
    pub fn request_shutdown_for_tests(&self) -> anyhow::Result<()> {
        self.request_shutdown()
    }
}

impl PrivilegedActionService for UnixSocketPrivilegedActionService {
    fn dry_run_candidate(
        &self,
        request: CandidateApplyRequest,
    ) -> anyhow::Result<CandidateDryRunRecord> {
        let response = self.call_worker(PrivilegedWorkerRequest::DryRun {
            plan: PrivilegedWorkerCandidatePlan::from_plan_request(&request.plan),
            policy: request.policy,
            context: request.context,
            max_plan_age_nanos: request.max_plan_age_nanos,
        })?;
        match response {
            PrivilegedWorkerResponse::DryRun { record } => Ok(record),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    fn apply_candidate(&self, request: CandidateApplyRequest) -> anyhow::Result<ApplyResult> {
        let response = self.call_worker(PrivilegedWorkerRequest::Apply {
            plan: PrivilegedWorkerCandidatePlan::from_plan_request(&request.plan),
            policy: request.policy,
            context: request.context,
            max_plan_age_nanos: request.max_plan_age_nanos,
        })?;
        match response {
            PrivilegedWorkerResponse::Apply { result } => Ok(result),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    fn apply_candidate_prepared(
        &self,
        request: CandidateApplyRequest,
        prepared: &mut PreparedHook<'_>,
    ) -> anyhow::Result<ApplyResult> {
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        let stream =
            super::worker_protocol::connect(self.socket_path(), deadline).with_context(|| {
                format!(
                    "failed to connect to privileged worker socket {}",
                    self.socket_path().display()
                )
            })?;
        send_frame(
            &stream,
            &PrivilegedWorkerRequest::ApplyPrepared {
                plan: PrivilegedWorkerCandidatePlan::from_plan_request(&request.plan),
                policy: request.policy,
                context: request.context,
                max_plan_age_nanos: request.max_plan_age_nanos,
            },
        )?;
        let (token, digest) =
            match read_response(&stream, self.socket_path(), PREPARED_REPLY_TIMEOUT)? {
                PrivilegedWorkerResponse::Prepared {
                    rollback,
                    snapshot_digest,
                } => (rollback, snapshot_digest),
                response @ PrivilegedWorkerResponse::Error { .. } => {
                    return Err(response.into_error());
                }
                other => return Err(unexpected_response_error(other)),
            };
        // The digest binds the commit to exactly this token; a worker that misreports it is refused.
        // The caller's hook journals the token durably and only then may the worker mutate.
        let decision: anyhow::Result<()> = if rollback_snapshot_digest(&token) == digest {
            prepared(&token)
        } else {
            Err(PrivilegedWorkerError::CommitRejected {
                reason: "the worker reported a snapshot digest that does not match its token"
                    .to_owned(),
            }
            .into())
        };
        send_frame(
            &stream,
            &PrivilegedWorkerRequest::CommitPrepared {
                commit: decision.is_ok(),
                snapshot_digest: digest,
            },
        )?;
        decision?;
        match read_response(&stream, self.socket_path(), FINAL_REPLY_TIMEOUT)? {
            PrivilegedWorkerResponse::Apply { result } => Ok(result),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }

    fn rollback(&self, request: RollbackRequest) -> anyhow::Result<RollbackResult> {
        let response = self.call_worker(PrivilegedWorkerRequest::Rollback {
            plan: PrivilegedWorkerCandidatePlan::from_plan_request(
                &CandidatePlanRequest::from_candidate(
                    request.candidate,
                    crate::audit::unix_nanos_now(),
                ),
            ),
            token: request.token,
            policy: request.policy,
            context: request.context,
        })?;
        match response {
            PrivilegedWorkerResponse::Rollback { result } => Ok(result),
            response @ PrivilegedWorkerResponse::Error { .. } => Err(response.into_error()),
            other => Err(unexpected_response_error(other)),
        }
    }
}

fn send_frame(stream: &UnixStream, request: &PrivilegedWorkerRequest) -> anyhow::Result<()> {
    super::worker_protocol::write_frame(stream, request, Instant::now() + REQUEST_TIMEOUT)
}

fn read_response(
    stream: &UnixStream,
    socket_path: &Path,
    timeout: Duration,
) -> anyhow::Result<PrivilegedWorkerResponse> {
    match super::worker_protocol::read_frame(stream, Instant::now() + timeout) {
        Err(error) if error.to_string().contains("empty privileged worker frame") => {
            Err(PrivilegedWorkerError::EmptyResponse {
                socket_path: socket_path.to_path_buf(),
            }
            .into())
        }
        result => result.with_context(|| {
            format!(
                "failed to read privileged worker response from {}",
                socket_path.display()
            )
        }),
    }
}
