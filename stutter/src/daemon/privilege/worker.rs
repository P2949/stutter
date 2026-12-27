//! Privileged worker process, socket lifecycle, and request execution.

use std::os::unix::fs::MetadataExt;

use super::{
    exchange::{CommitExchange, commit_timeout},
    worker_lifecycle::{
        prepare_privileged_worker_socket_path, remove_owned_socket, socket_identity,
    },
    worker_protocol::{read_frame, write_frame},
    *,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

pub fn default_privileged_worker_socket_path() -> anyhow::Result<PathBuf> {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        return Ok(PathBuf::from(runtime_dir).join("stutter-privileged-worker.sock"));
    }

    let Some(home) = std::env::var_os("HOME") else {
        return Err(PrivilegedWorkerError::MissingSocketRuntimeDirectory.into());
    };

    Ok(PathBuf::from(home)
        .join(".local")
        .join("state")
        .join("stutter")
        .join("privileged-worker.sock"))
}

pub fn run_privileged_worker(socket_path: &Path) -> anyhow::Result<()> {
    let service = InProcessPrivilegedActionService::default();
    run_privileged_worker_with_service(socket_path, &service)
}

pub fn run_privileged_worker_with_service(
    socket_path: &Path,
    service: &dyn PrivilegedActionService,
) -> anyhow::Result<()> {
    run_worker(socket_path, service, None)
}

pub(super) fn run_worker(
    socket_path: &Path,
    service: &dyn PrivilegedActionService,
    service_security: Option<(u32, crate::daemon_policy::DaemonPolicy)>,
) -> anyhow::Result<()> {
    prepare_privileged_worker_socket_path(socket_path)?;
    let listener = UnixListener::bind(socket_path).with_context(|| {
        format!(
            "failed to bind privileged worker socket {}",
            socket_path.display()
        )
    })?;
    let bound_identity = socket_identity(socket_path)?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600)).with_context(|| {
        format!(
            "failed to set permissions on privileged worker socket {}",
            socket_path.display()
        )
    })?;

    if let Some((uid, _)) = &service_security {
        std::os::unix::fs::chown(socket_path, Some(*uid), None)
            .context("set private service socket owner")?;
    }

    log::info!(
        "privileged_worker_listening socket={} auth=filesystem_permissions mode=0600",
        socket_path.display()
    );

    let result = loop {
        let stream = accept_with_retry(|| listener.accept().map(|(stream, _)| stream))
            .with_context(|| {
                format!(
                    "failed to accept privileged worker connection on {}",
                    socket_path.display()
                )
            })?;
        let peer = match super::peer::peer_credentials(&stream) {
            Ok(peer) => peer,
            Err(error) => {
                log::warn!("privileged_worker_peer_credentials_failed error={error}");
                continue;
            }
        };
        let owner = service_security
            .as_ref()
            .map(|(uid, _)| *uid)
            .unwrap_or(fs::metadata(socket_path)?.uid());
        if peer.uid != owner {
            log::warn!(
                "privileged_worker_peer_denied uid={} expected_uid={owner}",
                peer.uid
            );
            continue;
        }
        match handle_privileged_worker_connection(
            stream,
            service,
            service_security.as_ref().map(|(_, policy)| policy),
        ) {
            Ok(true) => break Ok(()),
            Ok(false) => {}
            Err(err) => {
                log::warn!("privileged_worker_connection_failed err={err:#}");
            }
        }
    };

    let cleanup_result = remove_owned_socket(socket_path, bound_identity).with_context(|| {
        format!(
            "failed to remove privileged worker socket {}",
            socket_path.display()
        )
    });
    result.and(cleanup_result)
}

fn accept_with_retry(
    mut accept: impl FnMut() -> std::io::Result<UnixStream>,
) -> std::io::Result<UnixStream> {
    loop {
        match accept() {
            Ok(stream) => return Ok(stream),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::WouldBlock
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn handle_privileged_worker_connection(
    stream: UnixStream,
    service: &dyn PrivilegedActionService,
    service_policy: Option<&crate::daemon_policy::DaemonPolicy>,
) -> anyhow::Result<bool> {
    let mut request = match read_privileged_worker_request(&stream) {
        Ok(request) => request,
        Err(err) => {
            let response = PrivilegedWorkerResponse::from_error(err);
            write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
            return Ok(false);
        }
    };
    if service.recovery_degraded()
        && matches!(
            request,
            PrivilegedWorkerRequest::Apply { .. } | PrivilegedWorkerRequest::ApplyPrepared { .. }
        )
    {
        let response = PrivilegedWorkerResponse::from_error(
            PrivilegedWorkerError::ServiceRecoveryDegraded.into(),
        );
        service.record_research_refusal(&request, &response);
        write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
        return Ok(false);
    }
    if service_policy.is_some()
        && let Err(error) = super::bounded::validate_request(&request)
    {
        let response = PrivilegedWorkerResponse::from_error(error);
        service.record_research_refusal(&request, &response);
        write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
        return Ok(false);
    }
    if service_policy.is_some() && matches!(request, PrivilegedWorkerRequest::Shutdown) {
        let response = PrivilegedWorkerResponse::from_error(
            PrivilegedWorkerError::BoundedServiceShutdownUnsupported.into(),
        );
        write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
        return Ok(false);
    }
    if let Some(service_policy) = service_policy {
        match &mut request {
            PrivilegedWorkerRequest::DryRun { policy, .. }
            | PrivilegedWorkerRequest::ApplyPrepared { policy, .. }
            | PrivilegedWorkerRequest::Rollback { policy, .. } => *policy = service_policy.clone(),
            _ => (), // The closed request validator has already rejected unprepared applies.
        }
    }
    if matches!(
        request,
        PrivilegedWorkerRequest::SettleIssuedTokens | PrivilegedWorkerRequest::FenceStatus
    ) {
        // Neither carries data. FenceStatus is read-only: the worker reads its own fence now.
        let response = match (&request, service_policy) {
            (PrivilegedWorkerRequest::FenceStatus, Some(_)) => service
                .fence_status()
                .map(|report| PrivilegedWorkerResponse::FenceStatus { report })
                .unwrap_or_else(PrivilegedWorkerResponse::from_error),
            (PrivilegedWorkerRequest::FenceStatus, None) => PrivilegedWorkerResponse::from_error(
                PrivilegedWorkerError::FenceStatusUnsupported.into(),
            ),
            (_, Some(policy)) => service
                .settle_issued_tokens(policy)
                .map(|outstanding| PrivilegedWorkerResponse::Settled { outstanding })
                .unwrap_or_else(PrivilegedWorkerResponse::from_error),
            (_, None) => PrivilegedWorkerResponse::from_error(
                PrivilegedWorkerError::SettleIssuedTokensUnsupported.into(),
            ),
        };
        record_control_audit(&PrivilegeAuditSink::default(), &request, &response);
        write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
        return Ok(false);
    }
    let shutdown = matches!(request, PrivilegedWorkerRequest::Shutdown);
    let request_for_refusal = request.clone();
    let response = if matches!(request, PrivilegedWorkerRequest::ApplyPrepared { .. }) {
        let audit_sink = PrivilegeAuditSink::default();
        let mut exchange = CommitExchange::new(&stream, commit_timeout());
        execute_privileged_worker_request_inner(
            request,
            service,
            &audit_sink,
            Some(&mut |token: &RollbackToken| exchange.prepare_and_wait(token)),
        )
    } else {
        execute_privileged_worker_request(request, service)
    };
    service.record_research_refusal(&request_for_refusal, &response);
    write_frame(&stream, &response, Instant::now() + RESPONSE_TIMEOUT)?;
    Ok(shutdown)
}

fn read_privileged_worker_request(stream: &UnixStream) -> anyhow::Result<PrivilegedWorkerRequest> {
    match read_frame(stream, Instant::now() + REQUEST_TIMEOUT) {
        Err(error) if error.to_string().contains("empty privileged worker frame") => {
            Err(PrivilegedWorkerError::EmptyRequest.into())
        }
        result => result.with_context(|| {
            "privileged_worker_decode_request_failed: invalid or incomplete worker request frame"
        }),
    }
}

pub(crate) fn execute_privileged_worker_request(
    request: PrivilegedWorkerRequest,
    service: &dyn PrivilegedActionService,
) -> PrivilegedWorkerResponse {
    let audit_sink = PrivilegeAuditSink::default();
    execute_privileged_worker_request_with_audit_sink(request, service, &audit_sink)
}

pub(crate) fn execute_privileged_worker_request_with_audit_sink(
    request: PrivilegedWorkerRequest,
    service: &dyn PrivilegedActionService,
    audit_sink: &PrivilegeAuditSink,
) -> PrivilegedWorkerResponse {
    execute_privileged_worker_request_inner(request, service, audit_sink, None)
}

/// The commit barrier of a two-phase apply: called with the durable rollback token, it answers
/// the controller and returns only once the controller committed.
type CommitBarrier<'a> = &'a mut dyn FnMut(&RollbackToken) -> anyhow::Result<()>;

fn execute_privileged_worker_request_inner(
    request: PrivilegedWorkerRequest,
    service: &dyn PrivilegedActionService,
    audit_sink: &PrivilegeAuditSink,
    barrier: Option<CommitBarrier<'_>>,
) -> PrivilegedWorkerResponse {
    let operation = request.operation();
    let request_name = request.request_name();
    let policy_intent = request.policy_intent();
    let descriptor = request.descriptor().cloned();
    let decision = PrivilegeCommandAllowlist.check(&PrivilegeCommandRequest {
        caller_role: PrivilegeProcessRole::ControlPlane,
        operation,
        transport: PrivilegeTransport::UnixSocket,
        authenticated: true,
        apply_authorized: true,
    });

    log::info!(
        "privileged_worker_boundary_decision request={} operation={} allowed={} reason_code={}",
        request_name,
        operation.as_str(),
        decision.allowed,
        decision.reason_code
    );

    record_worker_boundary_audit(
        audit_sink,
        PrivilegeBoundaryAuditInput {
            stage: "allowlist_decision",
            request_kind: request_name,
            operation,
            policy_intent: policy_intent.clone(),
            caller_role: PrivilegeProcessRole::ControlPlane,
            transport: PrivilegeTransport::UnixSocket,
            descriptor: descriptor.as_ref(),
            success: decision.allowed,
            reason_code: &decision.reason_code,
            detail: &decision.message,
            affected_tasks: 0,
            mutation: None,
        },
    );

    if !decision.allowed {
        return PrivilegedWorkerResponse::Error {
            reason_code: decision.reason_code,
            message: decision.message,
        };
    }

    let result = match request {
        PrivilegedWorkerRequest::DryRun {
            plan,
            policy,
            context,
            max_plan_age_nanos,
        } => plan.into_plan_request().and_then(|plan| {
            service
                .dry_run_candidate(CandidateApplyRequest {
                    plan,
                    policy,
                    context,
                    max_plan_age_nanos,
                })
                .map(|record| PrivilegedWorkerResponse::DryRun { record })
        }),
        PrivilegedWorkerRequest::Apply {
            plan,
            policy,
            context,
            max_plan_age_nanos,
        } => plan.into_plan_request().and_then(|plan| {
            service
                .apply_candidate(CandidateApplyRequest {
                    plan,
                    policy,
                    context,
                    max_plan_age_nanos,
                })
                .map(|result| PrivilegedWorkerResponse::Apply { result })
        }),
        PrivilegedWorkerRequest::ApplyPrepared {
            plan,
            policy,
            context,
            max_plan_age_nanos,
        } => match barrier {
            Some(barrier) => plan.into_plan_request().and_then(|plan| {
                service
                    .apply_candidate_prepared(
                        CandidateApplyRequest {
                            plan,
                            policy,
                            context,
                            max_plan_age_nanos,
                        },
                        barrier,
                    )
                    .map(|result| PrivilegedWorkerResponse::Apply { result })
            }),
            None => Err(anyhow::anyhow!(
                "privileged_prepared_apply_requires_stream: apply_prepared needs the exchange connection"
            )),
        },
        PrivilegedWorkerRequest::CommitPrepared { .. } => Err(anyhow::anyhow!(
            "privileged_commit_without_prepare: a commit is only valid as the answer to a prepare"
        )),
        PrivilegedWorkerRequest::Rollback {
            plan,
            token,
            policy,
            context,
        } => plan.into_plan_request().and_then(|plan| {
            service
                .rollback(RollbackRequest {
                    candidate: plan.candidate,
                    token,
                    policy,
                    context,
                })
                .map(|result| PrivilegedWorkerResponse::Rollback { result })
        }),
        PrivilegedWorkerRequest::SettleIssuedTokens => {
            Err(PrivilegedWorkerError::SettleIssuedTokensUnsupported.into())
        }
        PrivilegedWorkerRequest::FenceStatus => {
            Err(PrivilegedWorkerError::FenceStatusUnsupported.into())
        }
        PrivilegedWorkerRequest::Shutdown => Ok(PrivilegedWorkerResponse::Shutdown {
            message: "privileged worker shutdown requested".to_owned(),
        }),
    };

    let response = result.unwrap_or_else(PrivilegedWorkerResponse::from_error);
    let (success, stage, reason_code, detail, affected_tasks) = match &response {
        PrivilegedWorkerResponse::DryRun { record } => (
            true,
            "dry_run_completed",
            "dry_run_completed",
            "privileged worker dry-run completed",
            record.affected_tasks,
        ),
        PrivilegedWorkerResponse::Apply { result } => (
            true,
            "apply_completed",
            "apply_completed",
            "privileged worker apply completed",
            result.state.affected_tasks,
        ),
        PrivilegedWorkerResponse::Prepared { .. } => (
            true,
            "prepared",
            "prepared",
            "privileged worker prepared a restore snapshot",
            0,
        ),
        PrivilegedWorkerResponse::Rollback { result } => (
            true,
            "rollback_completed",
            "rollback_completed",
            "privileged worker rollback completed",
            result.affected_tasks,
        ),
        PrivilegedWorkerResponse::Shutdown { .. } => (
            true,
            "shutdown_completed",
            "shutdown_completed",
            "privileged worker shutdown completed",
            0,
        ),
        PrivilegedWorkerResponse::FenceStatus { .. } => (
            true,
            "fence_status_reported",
            "fence_status_reported",
            "privileged worker reported its validation fence",
            0,
        ),
        PrivilegedWorkerResponse::Settled { outstanding } => (
            true,
            "settle_completed",
            "settle_completed",
            "privileged worker settled its issued tokens",
            *outstanding,
        ),
        PrivilegedWorkerResponse::Error {
            reason_code,
            message,
        } => (
            false,
            "request_failed",
            reason_code.as_str(),
            message.as_str(),
            0,
        ),
    };
    record_worker_boundary_audit(
        audit_sink,
        PrivilegeBoundaryAuditInput {
            stage,
            request_kind: request_name,
            operation,
            policy_intent,
            caller_role: PrivilegeProcessRole::ControlPlane,
            transport: PrivilegeTransport::UnixSocket,
            descriptor: descriptor.as_ref(),
            success,
            reason_code,
            detail,
            affected_tasks,
            mutation: None,
        },
    );

    response
}

/// Settling restores every outstanding token and the fence report answers for it, so both leave a boundary record,
/// although neither passes the per-action allowlist.
fn record_control_audit(
    audit_sink: &PrivilegeAuditSink,
    request: &PrivilegedWorkerRequest,
    response: &PrivilegedWorkerResponse,
) {
    let (success, reason_code, detail, affected_tasks) = match response {
        PrivilegedWorkerResponse::Error {
            reason_code,
            message,
        } => (false, reason_code.as_str(), message.as_str(), 0),
        PrivilegedWorkerResponse::Settled { outstanding } => (
            true,
            "control_request_completed",
            "issued tokens restored",
            *outstanding,
        ),
        _ => (true, "control_request_completed", "state reported", 0),
    };
    record_worker_boundary_audit(
        audit_sink,
        PrivilegeBoundaryAuditInput {
            stage: "control_request",
            request_kind: request.request_name(),
            operation: request.operation(),
            policy_intent: request.policy_intent(),
            caller_role: PrivilegeProcessRole::ControlPlane,
            transport: PrivilegeTransport::UnixSocket,
            descriptor: None,
            success,
            reason_code,
            detail,
            affected_tasks,
            mutation: None,
        },
    );
}

fn record_worker_boundary_audit(
    audit_sink: &PrivilegeAuditSink,
    input: PrivilegeBoundaryAuditInput<'_>,
) {
    if let Err(err) = audit_sink.record_boundary(input) {
        log::warn!(
            "privileged_worker_boundary_audit_failed path={} err={err:#}",
            audit_sink.path().display()
        );
    }
}

#[cfg(test)]
mod accept_tests {
    use super::*;

    #[test]
    fn settling_issued_tokens_leaves_a_boundary_record() {
        let path = std::env::temp_dir().join(format!(
            "stutter-control-audit-{}.ndjson",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        record_control_audit(
            &PrivilegeAuditSink::to_path(&path),
            &PrivilegedWorkerRequest::SettleIssuedTokens,
            &PrivilegedWorkerResponse::Settled { outstanding: 2 },
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("stage=control_request"), "{text}");
        assert!(text.contains("request=settle_issued_tokens"), "{text}");
        assert!(text.contains("verdict=allow"), "{text}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn a_transient_accept_error_does_not_stop_the_worker() {
        let (_peer, accepted) = UnixStream::pair().unwrap();
        let mut calls = 0;
        let stream = accept_with_retry(|| {
            calls += 1;
            if calls == 1 {
                Err(std::io::Error::from(std::io::ErrorKind::Interrupted))
            } else {
                Ok(accepted.try_clone().unwrap())
            }
        })
        .unwrap();
        assert_eq!(calls, 2);
        drop(stream);
    }
}

#[cfg(test)]
mod bounded_control_tests {
    use super::*;

    fn bounded_control_response(request: PrivilegedWorkerRequest) -> PrivilegedWorkerResponse {
        let (worker_stream, client_stream) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || {
            let service = InProcessPrivilegedActionService::default();
            let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
                crate::daemon_policy::ActionSource::Test,
            );
            handle_privileged_worker_connection(worker_stream, &service, Some(&policy)).unwrap()
        });
        write_frame(&client_stream, &request, Instant::now() + REQUEST_TIMEOUT).unwrap();
        let response = read_frame(&client_stream, Instant::now() + RESPONSE_TIMEOUT).unwrap();
        assert!(!worker.join().unwrap());
        response
    }

    #[test]
    fn service_shutdown_is_refused_without_ending_the_worker() {
        let response = bounded_control_response(PrivilegedWorkerRequest::Shutdown);
        assert!(matches!(
            response,
            PrivilegedWorkerResponse::Error { reason_code, .. }
                if reason_code == "bounded_service_shutdown_unsupported"
        ));
    }

    #[test]
    fn token_retirement_and_restore_extensions_are_not_in_the_worker_protocol() {
        for operation in ["retire_issued_token", "restore_issued_token"] {
            let request = format!(
                r#"{{"request":"{operation}","snapshot_digest":"{}"}}"#,
                "0".repeat(64)
            );
            assert!(
                serde_json::from_str::<PrivilegedWorkerRequest>(&request).is_err(),
                "unexpected control request {operation} must fail closed"
            );
        }
    }
}

#[cfg(test)]
mod failed_connection_tests {
    use std::io::Write;

    use super::*;

    /// `false` means the accept loop goes on to the next connection.
    #[test]
    fn a_malformed_or_abandoned_request_is_answered_or_dropped_and_the_worker_keeps_serving() {
        let service = InProcessPrivilegedActionService::default();
        for bytes in [&b"not json\n"[..], &b"{\"request\":\"unknown\"}\n"[..], b""] {
            let (worker_stream, mut client) = UnixStream::pair().unwrap();
            client.write_all(bytes).unwrap();
            client.shutdown(std::net::Shutdown::Write).unwrap();
            let outcome = handle_privileged_worker_connection(worker_stream, &service, None);
            assert!(
                !matches!(outcome, Ok(true)),
                "{bytes:?} must not end the worker"
            );
        }
    }

    /// The controller asks what is still fenced after an exchange failed; the same worker
    /// answers it instead of being stuck or gone.
    #[test]
    fn fence_status_is_answered_after_a_failed_exchange() {
        let service = InProcessPrivilegedActionService::default();
        let policy = crate::daemon_policy::DaemonPolicy::apply_medium_risk(
            crate::daemon_policy::ActionSource::Test,
        );
        let (worker_stream, mut client) = UnixStream::pair().unwrap();
        client.write_all(b"{\"request\":").unwrap();
        drop(client);
        let failed = handle_privileged_worker_connection(worker_stream, &service, Some(&policy));
        assert!(!matches!(failed, Ok(true)));

        let (worker_stream, client) = UnixStream::pair().unwrap();
        write_frame(
            &client,
            &PrivilegedWorkerRequest::FenceStatus,
            Instant::now() + REQUEST_TIMEOUT,
        )
        .unwrap();
        assert!(
            !handle_privileged_worker_connection(worker_stream, &service, Some(&policy)).unwrap()
        );
        let response: PrivilegedWorkerResponse =
            read_frame(&client, Instant::now() + RESPONSE_TIMEOUT).unwrap();
        assert!(
            matches!(
                response,
                PrivilegedWorkerResponse::FenceStatus { .. }
                    | PrivilegedWorkerResponse::Error { .. }
            ),
            "{response:?}"
        );
    }
}
