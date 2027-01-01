//! Optional local research-control transport. It has no worker or launcher authority.
//!
//! Connections are bounded and parsed away from monitor ticks. The resident loop owns admission
//! and management; Steam execution and complete campaign recovery remain separate work.
use std::{
    fs::File,
    io::Write,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::{FileTypeExt, MetadataExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use tokio::{
    net::UnixListener,
    sync::{Semaphore, mpsc, oneshot},
    task::JoinHandle,
};

use super::research_recovery::{RecoveredCampaign, RecoveryJob};
#[path = "research_control_admission.rs"]
mod admission;
#[path = "research_control_commands.rs"]
mod commands;
#[path = "research_control_confinement.rs"]
mod confinement;
#[path = "research_control_drive.rs"]
mod drive;
#[path = "research_control_finalize.rs"]
pub(super) mod finalize;
#[path = "research_funnel.rs"]
mod funnel;
#[path = "research_control_historical.rs"]
mod historical;
#[cfg(feature = "wayland-probe")]
#[path = "research_control_idle.rs"]
mod idle;
#[path = "research_control_lifecycle.rs"]
mod lifecycle;
#[path = "research_control_report.rs"]
mod report;
#[path = "research_control_retire.rs"]
mod retire;
#[path = "research_control_retire_witness.rs"]
mod retire_witness;
#[path = "research_control_status.rs"]
mod status;
#[path = "research_control_study.rs"]
mod study;
pub(super) use drive::{
    FunnelBuilder, HostFactory, select_historical_factory, select_host_factory,
    select_recovery_factory,
};
pub(in crate::autotune::runtime) use funnel::select_funnel_builder;

use crate::autotune::research::{
    AuthenticatedRequest, CampaignBlockReason, CampaignFacts, CampaignLease, ResearchPhase,
    ResearchRequest, control_socket::SOCKET_NAME, receive_request,
};
const MAX_CONNECTIONS: usize = 8;
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Envelope {
    pub request: AuthenticatedRequest,
    pub reply: oneshot::Sender<String>,
}

struct ActiveCampaign {
    lease: CampaignLease,
    intent_sha256: String,
    deadline_unix_seconds: u64,
}

#[derive(Clone)]
struct TerminalCampaign {
    phase: ResearchPhase,
    intent_sha256: String,
    code: &'static str,
    report_persisted: Option<bool>,
    finalization_verified: Option<bool>,
    primary_cause: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum PendingTerminalTransition {
    Advance(ResearchPhase),
    Deadline,
    Health,
}

#[derive(Clone)]
struct PendingTerminalSettlement {
    terminal: TerminalCampaign,
    transition: PendingTerminalTransition,
}

/// Controller-owned admission and management state. The production controller supplies host
/// facts only after independently verifying source, policy, Steam installation and tool identity.
/// An absent context deliberately keeps submit fail-closed while status remains available.
pub(super) struct ResearchCoordinator {
    campaign_dir: Option<PathBuf>,
    study_dir: Option<PathBuf>,
    confirmed_study_filesystem: Option<u64>,
    host_sources: (Option<PathBuf>, Option<PathBuf>, Option<PathBuf>),
    storage_blocker: Option<&'static str>,
    facts: Option<CampaignFacts>,
    context_blocker: &'static str,
    admission: admission::AdmissionStatus,
    active: Option<ActiveCampaign>,
    terminal: Option<TerminalCampaign>,
    pending_terminal: Option<PendingTerminalSettlement>,
    terminal_recheck_pending: bool,
    submitted: bool,
    recovery_pending: bool,
    /// A sent launch request is unresolved: no abort, seal or retry may run until recovery.
    launch_unresolved: bool,
    recovery_attempted: bool,
    terminal_probe_attempted: bool,
    mutable_action_present: bool,
    cooldown: Option<crate::autotune::research::cooldown_record::CooldownSnapshot>,
    host_factory: Option<HostFactory>,
    /// Present only when the child-study funnel mode is enabled; absent runs the flat schedule.
    funnel_builder: Option<FunnelBuilder>,
    recovery_factory: Option<super::research_recovery::RecoveryFactory>,
    historical_factory: Option<super::research_recovery::RecoveryFactory>,
    /// The sealed receipt of a schema-1 campaign settled from an earlier boot; the campaign itself is never resumed.
    historical:
        Option<crate::autotune::research::lease_inspect::historical::HistoricalSettlementV1>,
    /// The first thing a historical settlement could not prove, and when to ask again. Status shows it.
    historical_pending: Option<(u64, String)>,
    /// How many transient historical failures this process has already looked past (a finite total, never reset by a change).
    historical_transient_looks: u32,
    /// A retirement record that could not be verified at startup or against the study root (Audit 32 section 3). Admission stays
    /// refused for the life of this controller: no recovery, settlement or other transition clears it.
    retirement_blocked: bool,
    settlement_socket: Option<PathBuf>,
    /// Replaces the worker socket as the source of the reading a retirement takes afresh (tests only set it).
    retire_tokens: Option<Box<dyn Fn() -> anyhow::Result<usize> + Send>>,
    driver: Option<drive::DriverState>,
    /// Off only in tests of other admission rules, which have no installed deployment to attest.
    launch_gate_enforced: bool,
    #[cfg(feature = "wayland-probe")]
    desktop_idle: idle::DesktopIdleState,
}

impl ResearchCoordinator {
    pub(super) fn owns_action_slot(&self) -> bool {
        self.active.is_some()
            || self.terminal_recheck_pending
            || self.storage_blocker == Some("UnsafeToResume")
            // A game that may still be confined is nobody else's to act on.
            || self.storage_blocker == Some("BlockedConfinementUnsettled")
    }

    pub(super) fn host_refresh_complete(&self) -> bool {
        self.submitted || (self.recovery_attempted && !self.recovery_pending)
    }

    pub(super) fn new(
        campaign_dir: Option<PathBuf>,
        facts: Option<CampaignFacts>,
        context_blocker: &'static str,
    ) -> Self {
        // An interrupted retirement is finished only against its own durable record. One that cannot be verified keeps admission
        // blocked even when the active directory looks empty: a reboot's tmpfiles can recreate it, and an empty directory alone
        // proves nothing about what was retired from it.
        let retirement_unverified = campaign_dir.as_deref().is_some_and(|dir| {
            crate::autotune::research::lease_inspect::campaign_retire::finish_interrupted(
                dir,
                crate::syscall::geteuid(),
            )
            .inspect_err(|error| {
                log::warn!("interrupted campaign retirement is unverified: {error:#}")
            })
            .is_err()
        });
        let storage_blocker = match campaign_dir.as_deref() {
            _ if retirement_unverified => Some("BlockedRetirementUnverified"),
            Some(dir) => campaign_storage_blocker(dir),
            None => Some("BlockedResearchStorage"),
        };
        let mutable_action_present = facts
            .as_ref()
            .is_some_and(|value| value.mutable_action_present);
        Self {
            campaign_dir,
            study_dir: None,
            confirmed_study_filesystem: None,
            host_sources: (None, None, None),
            storage_blocker,
            facts,
            context_blocker,
            admission: admission::AdmissionStatus::default(),
            active: None,
            terminal: None,
            pending_terminal: None,
            terminal_recheck_pending: false,
            submitted: false,
            recovery_pending: false,
            launch_unresolved: false,
            recovery_attempted: false,
            terminal_probe_attempted: false,
            mutable_action_present,
            cooldown: None,
            launch_gate_enforced: !cfg!(test),
            host_factory: None,
            funnel_builder: None,
            recovery_factory: None,
            historical_factory: None,
            historical: None,
            historical_pending: None,
            historical_transient_looks: 0,
            retirement_blocked: retirement_unverified,
            settlement_socket: None,
            retire_tokens: None,
            driver: None,
            #[cfg(feature = "wayland-probe")]
            desktop_idle: Default::default(),
        }
    }

    pub(super) fn set_mutable_action_present(&mut self, present: bool) {
        self.mutable_action_present = present;
        if let Some(facts) = self.facts.as_mut() {
            facts.mutable_action_present = present;
        }
    }

    pub(super) fn prepare_recovery(&mut self, now: u64) -> Option<RecoveryJob> {
        if self
            .historical_pending
            .as_ref()
            .is_some_and(|(not_before, _)| now < *not_before)
        {
            return None;
        }
        if self.storage_blocker != Some("UnsafeToResume")
            || self.recovery_pending
            || self.recovery_attempted
        {
            return None;
        }
        if self.mutable_action_present {
            return None;
        }
        let facts = self.facts.clone();
        if facts
            .as_ref()
            .is_some_and(|facts| facts.validation_override_present)
        {
            return None;
        }
        if facts.is_none() && self.terminal_probe_attempted {
            return None;
        }
        let dir = self.campaign_dir.clone()?;
        self.recovery_pending = true;
        if facts.is_some() {
            self.recovery_attempted = true;
        } else {
            self.terminal_probe_attempted = true;
        }
        Some(RecoveryJob {
            dir,
            historical: self.historical_factory.clone(),
            facts,
            now,
            study_dir: self.study_dir.clone(),
            witnesses: self.recovery_factory.clone(),
        })
    }

    pub(super) fn set_historical_factory(
        &mut self,
        factory: Option<super::research_recovery::RecoveryFactory>,
    ) {
        self.historical_factory = factory;
    }

    pub(super) fn set_recovery_factory(
        &mut self,
        factory: Option<super::research_recovery::RecoveryFactory>,
    ) {
        self.recovery_factory = factory;
    }

    pub(super) fn finish_recovery(&mut self, result: anyhow::Result<RecoveredCampaign>) {
        self.recovery_pending = false;
        if self.mutable_action_present {
            if let Ok(value) = &result {
                if value.facts.is_some() {
                    self.recovery_attempted = false;
                } else {
                    self.terminal_probe_attempted = false;
                }
            }
            return;
        }
        if self.absorb_historical(&result) {
            return;
        }
        let recovered = match result {
            Ok(value)
                if value.study_dir == self.study_dir
                    && value
                        .facts
                        .as_ref()
                        .is_none_or(|facts| self.facts.as_ref() == Some(facts)) =>
            {
                value
            }
            Ok(value) => {
                if value.facts.is_some() {
                    self.recovery_attempted = false;
                } else {
                    self.terminal_probe_attempted = false;
                }
                log::warn!("research recovery context changed");
                return;
            }
            Err(error) => {
                log::warn!("research recovery refused: {error:#}");
                return;
            }
        };
        let Some(lease) = recovered.lease else {
            return;
        };
        let digest = lease.intent_sha256().to_owned();
        self.submitted = true;
        self.storage_blocker = None;
        if matches!(
            lease.phase(),
            ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
        ) {
            self.terminal = Some(TerminalCampaign {
                phase: lease.phase(),
                intent_sha256: digest,
                report_persisted: None,
                finalization_verified: None,
                primary_cause: recovered.terminal_code.or_else(|| {
                    (lease.block_reason() == Some(CampaignBlockReason::GpuHealthIncident))
                        .then_some("BlockedGpuStability")
                }),
                code: recovered.terminal_code.unwrap_or(
                    match (lease.phase(), lease.block_reason()) {
                        (_, Some(CampaignBlockReason::DeadlineExpired)) => "DeadlineExpired",
                        (_, Some(CampaignBlockReason::GpuHealthIncident)) => "BlockedGpuStability",
                        (ResearchPhase::Completed, _) => "CompletedNeedsVerification",
                        (ResearchPhase::Aborted, _) => "Cancelled",
                        _ => "RecoveredBlocked",
                    },
                ),
            });
            self.seal_cooldown_if_ended_by(recovered.terminal_code);
            self.terminal_recheck_pending = lease.phase() == ResearchPhase::Completed
                || (lease.phase() == ResearchPhase::Blocked && self.terminal_preparation_exists());
            self.settle_confinement();
        } else {
            let deadline_unix_seconds = lease.deadline_unix_seconds();
            self.active = Some(ActiveCampaign {
                lease,
                intent_sha256: digest,
                deadline_unix_seconds,
            });
        }
    }

    pub(super) fn handle(&mut self, envelope: Envelope, now: u64) {
        self.on_deadline(now);
        if envelope.reply.is_closed()
            && matches!(envelope.request.request(), ResearchRequest::Submit { .. })
        {
            return;
        }
        let response = if envelope.request.revalidate_for_handling().is_err() {
            response("denied", "PeerChanged")
        } else {
            match envelope.request.request() {
                ResearchRequest::Status {} => self.status(),
                ResearchRequest::Facts {} => self.facts_response(),
                ResearchRequest::Submit { intent } => self.submit(
                    intent,
                    envelope.request.uid(),
                    envelope.request.pid(),
                    envelope.request.start_ticks(),
                    now,
                ),
                ResearchRequest::Pause {} => self.pause(now),
                ResearchRequest::Resume {} => self.resume(now),
                ResearchRequest::Cancel {} => self.cancel(now),
                ResearchRequest::Report {} => self.report_response(false, envelope.request.uid()),
                ResearchRequest::Verify {} => self.verify_response(envelope.request.uid()),
                ResearchRequest::Retire {} => self.retire(),
            }
        };
        let _ = envelope.reply.send(status::bounded(response));
    }

    fn submit(
        &mut self,
        intent: &crate::autotune::research::ResearchIntentV1,
        peer_uid: u32,
        peer_pid: u32,
        peer_start_ticks: u64,
        now: u64,
    ) -> String {
        if self.submitted {
            return self.retry_submission_status(intent, peer_uid);
        }
        if self.retirement_blocked {
            return response("blocked", "BlockedRetirementUnverified");
        }
        if let Some(code) = self.storage_blocker {
            return response("blocked", code);
        }
        let Some(dir) = self.campaign_dir.as_deref() else {
            return response("blocked", "BlockedResearchStorage");
        };
        if let Ok(digest) = intent.digest() {
            match crate::autotune::research::lease_inspect::campaign_retire::is_retired(
                dir, &digest,
            ) {
                Ok(false) => {}
                Ok(true) => return response("denied", "IntentAlreadyRetired"),
                // An archive that cannot be looked up is not an absent one.
                Err(error) => {
                    log::warn!("retirement archive lookup failed: {error:#}");
                    return response("blocked", "BlockedRetirementUnverified");
                }
            }
        }
        let Some(facts) = self.facts.as_ref() else {
            return response("blocked", self.context_blocker);
        };
        if !self.study_root_matches(facts) {
            return response("blocked", "BlockedStudyStorage");
        }
        if intent.uid != peer_uid {
            return response("denied", "WrongUser");
        }
        let digest = match intent.digest() {
            Ok(value) => value,
            Err(_) => return response("denied", "InvalidIntent"),
        };
        let opened = match crate::syscall::open_dir_no_symlinks(dir) {
            Ok(value) => value,
            Err(_) => return response("blocked", "BlockedResearchStorage"),
        };
        let peer = (peer_pid, peer_start_ticks);
        if let Some(code) = self.deployment_refusal(intent, &digest) {
            return response("blocked", code);
        }
        let lease = match self.admit_lease(opened, (intent, facts), now, peer, &digest) {
            Ok(value) => value,
            Err((state, code)) => return response(state, code),
        };
        self.submitted = true;
        self.active = Some(ActiveCampaign {
            lease,
            intent_sha256: digest,
            deadline_unix_seconds: intent.deadline_unix_seconds,
        });
        let Some(active) = self.active.as_mut() else {
            return response("blocked", "InternalStateError");
        };
        for phase in [
            ResearchPhase::Preflight,
            ResearchPhase::Prepared,
            ResearchPhase::AwaitSafeWindow,
        ] {
            if active.lease.advance(phase, now).is_err() {
                return self.block_after_admission(now, "AdmissionPersistenceFailed");
            }
        }
        let intent_digest = self
            .active
            .as_ref()
            .map(|active| active.intent_sha256.clone());
        if let Some(digest) = intent_digest
            && let Err(error) = self.attach_driver(intent, &digest)
        {
            log::error!("research driver could not be attached: {error:#}");
            // A host refusal names what is wrong, such as an updated game; anything else is storage.
            let code = crate::autotune::research::final_bundle::leading_code(&error.to_string());
            return self.block_after_admission(now, code.unwrap_or("DriverStorageFailed"));
        }
        self.status()
    }

    fn block_after_admission(&mut self, now: u64, code: &'static str) -> String {
        if let Some(active) = self.active.as_mut() {
            let phase = active.lease.phase();
            if !matches!(
                phase,
                ResearchPhase::Completed | ResearchPhase::Blocked | ResearchPhase::Aborted
            ) && active.lease.advance(ResearchPhase::Restoring, now).is_ok()
            {
                let _ = active.lease.advance(ResearchPhase::Blocked, now);
            }
            return response("blocked", code);
        }
        response("blocked", code)
    }
}

fn campaign_storage_blocker(dir: &Path) -> Option<&'static str> {
    let Ok(opened) = crate::syscall::open_dir_no_symlinks(dir) else {
        return Some("BlockedResearchStorage");
    };
    let file = File::from(opened);
    let Ok(metadata) = file.metadata() else {
        return Some("BlockedResearchStorage");
    };
    if !metadata.is_dir()
        || metadata.uid() != crate::syscall::geteuid()
        || metadata.mode() & 0o077 != 0
    {
        return Some("BlockedResearchStorage");
    }
    // A crash before the intent was published leaves nothing to resume. One that cannot be removed still blocks.
    if let Ok(copy) = file.try_clone() {
        let _ = CampaignLease::discard_uncommitted_intent(copy.into(), crate::syscall::geteuid());
    }
    match std::fs::read_dir(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(mut entries) => match entries.next() {
            None => None,
            Some(Ok(_)) => Some("UnsafeToResume"),
            Some(Err(_)) => Some("BlockedResearchStorage"),
        },
        Err(_) => Some("BlockedResearchStorage"),
    }
}

fn response(status: &str, code: &str) -> String {
    serde_json::json!({ "status": status, "code": code }).to_string() + "\n"
}

pub(super) struct ResearchServer {
    task: JoinHandle<()>,
    // Drop the socket guard before closing the descriptor embedded in its anchored path.
    _socket: SocketGuard,
    _directory_lock: File,
}

struct SocketGuard {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
            && meta.dev() == self.dev
            && meta.ino() == self.ino
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl ResearchServer {
    pub async fn bind(dir: &Path, sender: mpsc::Sender<Envelope>) -> anyhow::Result<Self> {
        let uid = crate::syscall::geteuid();
        anyhow::ensure!(uid != 0, "research control cannot run as root");
        let directory_lock = File::from(crate::syscall::open_dir_no_symlinks(dir)?);
        let dir_meta = directory_lock.metadata()?;
        anyhow::ensure!(
            dir_meta.is_dir() && dir_meta.uid() == uid && dir_meta.mode() & 0o077 == 0,
            "untrusted research socket directory"
        );
        anyhow::ensure!(
            crate::syscall::flock_exclusive_nonblocking(directory_lock.as_fd()),
            "research controller already owns this directory"
        );
        // All socket operations use the pinned directory, even if its path is renamed.
        let socket = PathBuf::from(format!(
            "/proc/self/fd/{}/{SOCKET_NAME}",
            directory_lock.as_raw_fd()
        ));
        if let Ok(old) = std::fs::symlink_metadata(&socket) {
            anyhow::ensure!(
                old.file_type().is_socket()
                    && old.uid() == uid
                    && old.nlink() == 1
                    && old.mode() & 0o077 == 0,
                "refusing to replace an untrusted research socket path"
            );
            match tokio::time::timeout(
                Duration::from_millis(250),
                tokio::net::UnixStream::connect(&socket),
            )
            .await
            {
                Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionRefused => {}
                _ => anyhow::bail!("research socket is live or its state is unknown"),
            }
            let current = std::fs::symlink_metadata(&socket)?;
            anyhow::ensure!(
                current.file_type().is_socket()
                    && current.dev() == old.dev()
                    && current.ino() == old.ino(),
                "research socket changed during stale check"
            );
            std::fs::remove_file(&socket)?;
        }
        let listener = std::os::unix::net::UnixListener::bind(&socket)?;
        let meta = std::fs::symlink_metadata(&socket)?;
        anyhow::ensure!(
            meta.file_type().is_socket() && meta.uid() == uid && meta.nlink() == 1,
            "research socket identity mismatch"
        );
        let socket_guard = SocketGuard {
            path: socket,
            dev: meta.dev(),
            ino: meta.ino(),
        };
        crate::syscall::chmod_nofollow_at(directory_lock.as_fd(), c"research.sock", 0o600)?;
        listener.set_nonblocking(true)?;
        let current = std::fs::symlink_metadata(&socket_guard.path)?;
        anyhow::ensure!(
            current.file_type().is_socket()
                && current.dev() == socket_guard.dev
                && current.ino() == socket_guard.ino
                && current.mode() & 0o077 == 0,
            "research socket changed during binding"
        );
        let listener = UnixListener::from_std(listener)?;
        let task = tokio::spawn(accept_connections(listener, uid, sender));
        Ok(Self {
            task,
            _socket: socket_guard,
            _directory_lock: directory_lock,
        })
    }
}

impl Drop for ResearchServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn accept_connections(listener: UnixListener, uid: u32, sender: mpsc::Sender<Envelope>) {
    let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    loop {
        let (stream, _) = match listener.accept().await {
            Ok(connection) => connection,
            Err(error) => {
                log::warn!("research control listener stopped: {error}");
                break;
            }
        };
        let Ok(permit) = permits.clone().try_acquire_owned() else {
            continue;
        };
        let Ok(stream) = stream.into_std() else {
            continue;
        };
        if stream.set_nonblocking(false).is_err() {
            continue;
        }
        let sender = sender.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Ok((mut stream, Ok(request))) = tokio::task::spawn_blocking(move || {
                let request = receive_request(&stream, uid);
                (stream, request)
            })
            .await
            else {
                return;
            };
            let (reply, answer) = oneshot::channel();
            let wait =
                crate::autotune::research::reply_deadline(request.request(), RESPONSE_TIMEOUT);
            if sender.try_send(Envelope { request, reply }).is_err() {
                return;
            }
            let Ok(Ok(response)) = tokio::time::timeout(wait, answer).await else {
                return;
            };
            let _ = tokio::task::spawn_blocking(move || {
                stream.set_write_timeout(Some(RESPONSE_TIMEOUT))?;
                stream.write_all(response.as_bytes())
            })
            .await;
        });
    }
}

#[cfg(test)]
#[path = "research_control_tests.rs"]
mod tests;
