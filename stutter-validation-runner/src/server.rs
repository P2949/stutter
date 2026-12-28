//! The runner service. Policy lives here: peer credentials and the root-owned authorization
//! gate every request; durable state is written before any reboot; corrupt state stops every
//! action that could reboot. Mechanical steps are delegated to `ActionExecutor`/`BootControl`.
use std::{
    fs,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    boot::BootControl,
    model::{
        Authorization, BoundedServiceAction, Envelope, ErrorCode, Request, Response, RunnerAction,
        SCHEMA_VERSION,
    },
    process::ActionExecutor,
    protocol::{read_frame_deadline, write_frame_deadline},
    state::{RequestReservation, RunnerState, StateDir, StateError, unix_ms},
    sys::{PeerCredentials, peer_credentials},
};

pub struct Server {
    pub authorization: Authorization,
    pub state: StateDir,
    executor: Arc<dyn ActionExecutor>,
    boot: Arc<dyn BootControl>,
    pub(crate) online_cpus: std::collections::BTreeSet<u32>,
    /// One exclusive action (suite, burst, boot step) at a time.
    busy: Mutex<()>,
    /// Set before cancellation waits for `busy`, so an admitted reboot can still observe it.
    cancel_requested: AtomicBool,
    #[cfg(test)]
    before_reboot: Mutex<Option<Arc<RebootTestGate>>>,
}

#[cfg(test)]
pub(crate) struct RebootTestGate {
    pub(crate) entered: std::sync::Barrier,
    pub(crate) release: std::sync::Barrier,
}

const CONNECTION_WORKERS: usize = 4;
const CONNECTION_QUEUE: usize = 8;
const FRAME_DEADLINE: Duration = Duration::from_secs(10);
const REJECTION_WRITE_DEADLINE: Duration = Duration::from_millis(250);
const CANCEL_ADMISSION_DEADLINE: Duration = Duration::from_secs(30);

/// The online CPU IDs. They may be sparse, so neither a count nor a bound names them.
fn online_cpu_ids() -> std::collections::BTreeSet<u32> {
    std::fs::read_to_string("/sys/devices/system/cpu/online")
        .ok()
        .and_then(|text| parse_cpu_ids(&text))
        .unwrap_or_default()
}

fn parse_cpu_ids(list: &str) -> Option<std::collections::BTreeSet<u32>> {
    let mut ids = std::collections::BTreeSet::new();
    for range in list.trim().split(',') {
        let (low, high) = range.split_once('-').unwrap_or((range, range));
        let (low, high): (u32, u32) = (low.parse().ok()?, high.parse().ok()?);
        if low > high || high >= 8192 {
            return None;
        }
        ids.extend(low..=high);
    }
    Some(ids)
}

impl Server {
    pub fn new(
        authorization: Authorization,
        state: StateDir,
        executor: Arc<dyn ActionExecutor>,
        boot: Arc<dyn BootControl>,
    ) -> Self {
        Self {
            authorization,
            state,
            executor,
            boot,
            online_cpus: online_cpu_ids(),
            busy: Mutex::new(()),
            cancel_requested: AtomicBool::new(false),
            #[cfg(test)]
            before_reboot: Mutex::new(None),
        }
    }

    /// What a cancellation that timed out waiting for running work leaves behind.
    #[cfg(test)]
    pub(crate) fn request_cancel_without_persisting(&self) {
        self.cancel_requested.store(true, Ordering::Release);
    }

    #[cfg(test)]
    pub(crate) fn set_before_reboot_gate(&self, gate: Arc<RebootTestGate>) {
        *self
            .before_reboot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate);
    }

    /// Authorizes and reserves a request before any effect; only authorized outcomes are receipted.
    pub fn handle(&self, peer: PeerCredentials, envelope: Envelope) -> Response {
        let request_id = envelope.request_id.clone();
        let bound = self.online_cpus.last().map_or(0, |last| last + 1);
        match self.authorization.authorize(&peer, &envelope, bound) {
            Err((code, message)) => Response::rejected(&request_id, code, message),
            Ok(())
                if matches!(&envelope.body, Request::ExecuteSchedulerBurst { cpu, .. }
                    if !self.online_cpus.contains(cpu)) =>
            {
                Response::rejected(
                    &request_id,
                    ErrorCode::InvalidArgument,
                    "cpu is not an online cpu",
                )
            }
            Ok(()) => {
                let digest = match serde_json::to_vec(&envelope) {
                    Ok(bytes) => stutter_core::hash::sha256_hex(&bytes),
                    Err(error) => {
                        return Response::failed(
                            &request_id,
                            ErrorCode::InvalidArgument,
                            format!("could not digest request: {error}"),
                        );
                    }
                };
                match self.state.reserve_request(
                    &self.authorization.campaign_id,
                    &request_id,
                    &digest,
                ) {
                    Ok(RequestReservation::Settled(response)) => return response,
                    Ok(RequestReservation::Refused(message)) => {
                        return Response::rejected(&request_id, ErrorCode::Busy, message);
                    }
                    Ok(RequestReservation::New) => {}
                    Err(error) => {
                        return Response::failed(
                            &request_id,
                            ErrorCode::CorruptState,
                            format!("could not reserve request: {error}"),
                        );
                    }
                }
                if matches!(envelope.body, Request::CancelCampaign) {
                    self.cancel_requested.store(true, Ordering::Release);
                    self.executor.request_cancel();
                }
                let response = self.dispatch(&envelope);
                self.receipt(&peer, &envelope, &digest, response)
            }
        }
    }

    fn receipt(
        &self,
        peer: &PeerCredentials,
        envelope: &Envelope,
        digest: &str,
        mut response: Response,
    ) -> Response {
        // Request ids are validated safe identifiers only after authorization; an invalid one
        // from a rejected request must never become a path.
        if !crate::authorization::is_safe_identifier(&envelope.request_id) {
            return response;
        }
        let id = format!("{}.json", envelope.request_id);
        response.receipt = Some(id.clone());
        let body = json!({
            "schema_version": SCHEMA_VERSION,
            "campaign_id": &self.authorization.campaign_id,
            "request_id": &envelope.request_id,
            "digest": digest,
            "task_id": &envelope.task_id,
            "action": envelope.body.action(),
            "peer_uid": peer.uid,
            "peer_pid": peer.pid,
            "response": &response,
            "unix_ms": unix_ms(),
        });
        if self
            .state
            .write_receipt(&envelope.request_id, digest, &body)
            .is_err()
        {
            response.receipt = None;
        }
        response
    }

    fn dispatch(&self, envelope: &Envelope) -> Response {
        let id = envelope.request_id.as_str();
        let action = envelope.body.action();
        // State-changing requests enter one serialized authority, then reload state only after
        // admission. Status remains a read-only snapshot and need not wait for a long effect.
        let _transition = if matches!(envelope.body, Request::Status) {
            None
        } else if matches!(envelope.body, Request::CancelCampaign) {
            let started = Instant::now();
            loop {
                match self.busy.try_lock() {
                    Ok(guard) => break Some(guard),
                    Err(_) if started.elapsed() >= CANCEL_ADMISSION_DEADLINE => {
                        return Response::rejected(
                            id,
                            ErrorCode::Busy,
                            "active work did not settle before the cancellation deadline",
                        );
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(20)),
                }
            }
        } else {
            match self.busy.try_lock() {
                Ok(guard) => Some(guard),
                Err(_) => {
                    return Response::rejected(
                        id,
                        ErrorCode::Busy,
                        "another privileged action is running",
                    );
                }
            }
        };
        let mut state = match self.state.load(&self.authorization.campaign_id) {
            Ok(state) => state,
            // Corrupt state stops everything that could act; it is reported, never repaired.
            Err(error @ (StateError::Corrupt(_) | StateError::Io(_))) => {
                return Response::failed(id, ErrorCode::CorruptState, error.to_string());
            }
        };
        // A cancelled campaign may still be inspected, cancelled again, and have what it started stopped
        // and removed; nothing can start, restart, mutate or reboot.
        let cleanup_only = matches!(
            envelope.body,
            Request::BoundedService {
                action: BoundedServiceAction::Stop | BoundedServiceAction::UninstallPinned
            } | Request::StopAutotunePrivilegedWorker
        );
        // A cancellation that timed out waiting for running work is not yet persisted, but it was asked for.
        if (state.cancelled || self.cancel_requested.load(Ordering::Acquire))
            && !cleanup_only
            && !matches!(action, RunnerAction::Status | RunnerAction::CancelCampaign)
        {
            return Response::rejected(id, ErrorCode::Cancelled, "the campaign was cancelled");
        }
        match &envelope.body {
            Request::Status => Response::ok(
                id,
                None,
                status_data(&self.authorization, &state, self.boot.describe()),
            ),
            Request::CancelCampaign => {
                state.cancelled = true;
                state.resume_pending = false;
                if let Err(error) = self.save_state(&state) {
                    return Response::failed(
                        id,
                        ErrorCode::CorruptState,
                        format!("cancellation was not persisted; boot state unchanged: {error}"),
                    );
                }
                // Keep the prepared boot intent until the external clear is confirmed, so a
                // restart can retry recovery after an ambiguous command failure.
                if let Err(message) = self.boot.restore_default() {
                    return Response::failed(id, ErrorCode::Unsupported, message);
                }
                state.pending_boot_entry = None;
                let data = json!({"cancelled": true, "boot_restored": true});
                self.persist(id, &state, data)
            }
            _ => self.exclusive(envelope, state),
        }
    }

    fn persist(&self, id: &str, state: &RunnerState, data: Value) -> Response {
        match self.save_state(state) {
            Ok(()) => Response::ok(id, None, data),
            Err(error) => Response::failed(
                id,
                ErrorCode::CorruptState,
                format!("could not persist state: {error}"),
            ),
        }
    }

    fn save_state(&self, state: &RunnerState) -> std::io::Result<()> {
        let mut next = state.clone();
        let current = self
            .state
            .load(&self.authorization.campaign_id)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        next.cancelled |= current.cancelled;
        self.state.save(&next)
    }

    fn exclusive(&self, envelope: &Envelope, mut state: RunnerState) -> Response {
        let id = envelope.request_id.as_str();
        let from_denial =
            |(code, message): (ErrorCode, String)| Response::failed(id, code, message);
        match &envelope.body {
            Request::BoundedService { action } => self
                .executor
                .bounded_service(&self.authorization, *action)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::ExecuteLiveSuite { .. } => self
                .executor
                .live_suite(&self.authorization, envelope)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::ExecuteSchedulerBurst { .. } => self
                .executor
                .scheduler_burst(&self.authorization, envelope)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::ExecuteRecording { .. } => self
                .executor
                .recording(&self.authorization, envelope)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::ExecuteWorkloadOverhead { .. } => self
                .executor
                .workload_overhead(&self.authorization, envelope)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::StartAutotunePrivilegedWorker => self
                .executor
                .start_privileged_worker(&self.authorization)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::IssueOfflineReceipt {
                scope,
                lifetime_seconds,
            } => self
                .executor
                .issue_offline_receipt(&self.authorization, *scope, *lifetime_seconds)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::StopAutotunePrivilegedWorker => self
                .executor
                .stop_privileged_worker(&self.authorization)
                .map_or_else(from_denial, |data| Response::ok(id, None, data)),
            Request::SetNextBoot { entry_id } | Request::PrepareKernelCycle { entry_id } => {
                state.pending_boot_entry = Some(entry_id.clone());
                if let Err(error) = self.save_state(&state) {
                    return Response::failed(
                        id,
                        ErrorCode::CorruptState,
                        format!(
                            "boot selection not attempted because intent was not durable: {error}"
                        ),
                    );
                }
                match self.boot.set_next_boot(entry_id) {
                    Ok(()) => match self.boot.oneshot_entry() {
                        Ok(Some(selected)) if selected == *entry_id => {
                            self.persist(id, &state, json!({"next_boot": entry_id}))
                        }
                        Ok(selected) => Response::failed(
                            id,
                            ErrorCode::ExecutionFailed,
                            format!("one-shot readback {selected:?} differs from requested entry"),
                        ),
                        Err(message) => Response::failed(id, ErrorCode::ExecutionFailed, message),
                    },
                    Err(message) => Response::failed(id, ErrorCode::Unsupported, message),
                }
            }
            Request::Reboot => {
                if self.cancel_requested.load(Ordering::Acquire) {
                    return Response::rejected(
                        id,
                        ErrorCode::Cancelled,
                        "cancellation arrived before reboot state was committed",
                    );
                }
                if state.reboots_used >= self.authorization.max_reboots {
                    return Response::rejected(
                        id,
                        ErrorCode::RebootBudgetExhausted,
                        "the reboot budget is spent",
                    );
                }
                // Durable first: the budget and the resume flag survive the reboot even if
                // the process dies before it returns.
                state.reboots_used += 1;
                state.resume_pending = true;
                if let Err(error) = self.save_state(&state) {
                    return Response::failed(
                        id,
                        ErrorCode::CorruptState,
                        format!("not rebooting: {error}"),
                    );
                }
                #[cfg(test)]
                if let Some(gate) = self
                    .before_reboot
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take()
                {
                    gate.entered.wait();
                    gate.release.wait();
                }
                // Cancellation is signalled before its request waits for the exclusive lock.
                // If it arrived after the durable reservation but before this external effect,
                // cancel the reservation and persist the sticky cancellation instead.
                if self.cancel_requested.load(Ordering::Acquire) {
                    state.cancelled = true;
                    state.resume_pending = false;
                    state.reboots_used = state.reboots_used.saturating_sub(1);
                    if let Err(error) = self.save_state(&state) {
                        return Response::failed(
                            id,
                            ErrorCode::CorruptState,
                            format!("cancelled reboot reservation could not be persisted: {error}"),
                        );
                    }
                    return Response::rejected(
                        id,
                        ErrorCode::Cancelled,
                        "cancellation arrived before reboot was invoked",
                    );
                }
                match self.boot.reboot() {
                    Ok(()) => Response::ok(
                        id,
                        None,
                        json!({"rebooting": true, "reboots_used": state.reboots_used}),
                    ),
                    Err(message) => Response::failed(
                        id,
                        ErrorCode::Unsupported,
                        format!(
                            "reboot command outcome is ambiguous; budget remains consumed: {message}"
                        ),
                    ),
                }
            }
            Request::ResumeCampaign => {
                if let Err(message) = self.boot.restore_default() {
                    return Response::failed(id, ErrorCode::Unsupported, message);
                }
                state.resume_pending = false;
                state.pending_boot_entry = None;
                self.persist(id, &state, json!({"resumed": true}))
            }
            Request::Status | Request::CancelCampaign => {
                Response::failed(id, ErrorCode::Unsupported, "unreachable")
            }
        }
    }

    /// Serves on `socket` until the process ends. The socket is owned by the campaign user
    /// with mode 0600, and every request is additionally checked against `SO_PEERCRED`.
    pub fn serve(self: Arc<Self>, socket: &Path) -> std::io::Result<()> {
        crate::secure_output::prepare_socket_parent(socket, self.authorization.owner_uid)?;
        let listener = UnixListener::bind(socket)?;
        fs::set_permissions(socket, fs::Permissions::from_mode(0o600))?;
        if crate::sys::effective_uid() == 0 {
            std::os::unix::fs::chown(
                socket,
                Some(self.authorization.owner_uid),
                Some(self.authorization.owner_gid),
            )?;
        }
        let (sender, receiver) =
            mpsc::sync_channel::<(UnixStream, PeerCredentials, Instant)>(CONNECTION_QUEUE);
        let receiver = Arc::new(Mutex::new(receiver));
        for index in 0..CONNECTION_WORKERS {
            let server = Arc::clone(&self);
            let receiver = Arc::clone(&receiver);
            std::thread::Builder::new()
                .name(format!("stutter-validation-connection-{index}"))
                .spawn(move || {
                    loop {
                        let connection = receiver
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .recv();
                        let Ok((stream, peer, deadline)) = connection else {
                            break;
                        };
                        server.serve_peer_stream(stream, peer, deadline);
                    }
                })?;
        }
        // A separate bounded slot remains available for status and cancellation when ordinary
        // connection workers and their queue are saturated.
        let (recovery_sender, recovery_receiver) =
            mpsc::sync_channel::<(UnixStream, PeerCredentials, Instant)>(1);
        let recovery_server = Arc::clone(&self);
        std::thread::Builder::new()
            .name("stutter-validation-recovery".to_owned())
            .spawn(move || {
                while let Ok((stream, peer, deadline)) = recovery_receiver.recv() {
                    recovery_server.serve_recovery_stream(stream, peer, deadline);
                }
            })?;
        for accepted in listener.incoming() {
            let Ok(mut stream) = accepted else { continue };
            let accepted_at = Instant::now();
            let peer = match peer_credentials(&stream) {
                Ok(peer) => peer,
                Err(_) => continue,
            };
            if peer.uid != self.authorization.owner_uid {
                let response = Response::rejected(
                    "unknown",
                    ErrorCode::UnauthorizedPeer,
                    "peer uid is not the campaign owner",
                );
                let _ = write_frame_deadline(
                    &mut stream,
                    &response,
                    Instant::now() + REJECTION_WRITE_DEADLINE,
                );
                continue;
            }
            match sender.try_send((stream, peer, accepted_at + FRAME_DEADLINE)) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full((stream, peer, deadline))) => {
                    if let Err(mpsc::TrySendError::Full((mut stream, _, _))) =
                        recovery_sender.try_send((stream, peer, deadline))
                    {
                        let response = Response::rejected(
                            "unknown",
                            ErrorCode::Busy,
                            "validation request and recovery queues are full",
                        );
                        let _ = write_frame_deadline(
                            &mut stream,
                            &response,
                            Instant::now() + REJECTION_WRITE_DEADLINE,
                        );
                    }
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return Err(std::io::Error::other("connection worker queue stopped"));
                }
            }
        }
        Ok(())
    }

    pub fn serve_connection(&self, stream: UnixStream) {
        let Ok(peer) = peer_credentials(&stream) else {
            return;
        };
        self.serve_peer_stream(stream, peer, Instant::now() + FRAME_DEADLINE);
    }

    fn serve_peer_stream(&self, mut stream: UnixStream, peer: PeerCredentials, deadline: Instant) {
        let envelope: Envelope = match read_frame_deadline(&mut stream, deadline) {
            Ok(envelope) => envelope,
            Err(error) => {
                let response = Response::rejected(
                    "unknown",
                    ErrorCode::InvalidArgument,
                    format!("unreadable request: {error}"),
                );
                let _ = write_frame_deadline(
                    &mut stream,
                    &response,
                    Instant::now() + REJECTION_WRITE_DEADLINE,
                );
                return;
            }
        };
        self.serve_envelope(stream, peer, envelope);
    }

    fn serve_recovery_stream(
        &self,
        mut stream: UnixStream,
        peer: PeerCredentials,
        deadline: Instant,
    ) {
        let envelope: Envelope = match read_frame_deadline(&mut stream, deadline) {
            Ok(envelope) => envelope,
            Err(error) => {
                let response = Response::rejected(
                    "unknown",
                    ErrorCode::InvalidArgument,
                    format!("unreadable request: {error}"),
                );
                let _ = write_frame_deadline(
                    &mut stream,
                    &response,
                    Instant::now() + REJECTION_WRITE_DEADLINE,
                );
                return;
            }
        };
        if !matches!(envelope.body, Request::Status | Request::CancelCampaign) {
            let response = Response::rejected(
                &envelope.request_id,
                ErrorCode::Busy,
                "ordinary request capacity is saturated",
            );
            let _ = write_frame_deadline(
                &mut stream,
                &response,
                Instant::now() + REJECTION_WRITE_DEADLINE,
            );
            return;
        }
        self.serve_envelope(stream, peer, envelope);
    }

    fn serve_envelope(&self, mut stream: UnixStream, peer: PeerCredentials, envelope: Envelope) {
        let response = self.handle(peer, envelope);
        let _ = write_frame_deadline(&mut stream, &response, Instant::now() + FRAME_DEADLINE);
    }
}

fn status_data(authorization: &Authorization, state: &RunnerState, boot: Value) -> Value {
    json!({
        "campaign_id": authorization.campaign_id,
        "reboots_used": state.reboots_used,
        "max_reboots": authorization.max_reboots,
        "cancelled": state.cancelled,
        "resume_pending": state.resume_pending,
        "pending_boot_entry": state.pending_boot_entry,
        "grants": authorization.grants.len(),
        "xtask_sha256": authorization.xtask_sha256,
        "stutter_sha256": authorization.stutter_sha256,
        "allowed_boot_entries": authorization.allowed_boot_entries,
        "original_boot_entry": authorization.original_boot_entry,
        "boot": boot,
    })
}

#[cfg(test)]
mod cpu_id_tests {
    use super::parse_cpu_ids;

    #[test]
    fn sparse_cpu_lists_name_exactly_their_ids() {
        let ids = parse_cpu_ids("0,2-3,6\n").unwrap();
        assert_eq!(ids.into_iter().collect::<Vec<_>>(), [0, 2, 3, 6]);
        assert!(parse_cpu_ids("").is_none() && parse_cpu_ids("3-1").is_none());
    }
}
