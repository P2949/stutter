//! Experimental `SteamPort` pieces. The candidate Steam launch and native benchmark flag are not
//! qualified. The process-name scan is only a conservative prefilter, not proof of ownership or
//! absence of unrelated games. Result detection and actual game-tree settlement remain unverified.

use std::{
    fs::File,
    io::Read,
    os::{
        fd::{AsFd, AsRawFd},
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    AttemptSlot, SteamClientIdentity, SteamProcessIdentity,
    dispatch_context::{DispatchContextV1, inspect_dispatcher_start},
    driver::{IdleRecheck, LaunchUnresolved},
    driver_failure::{FailureClass as Class, LaunchFailure},
    gpu_health::{GpuGuard, GpuResetProbe},
    launch_ticket::SteamVerb,
    launch_txn::UserManagerPort,
    steam_host::{GameState, SteamPort},
    transient_launch::launch_through_manager,
    user_launcher::UserLaunchRequest,
};

pub type PrepareRequest =
    Box<dyn FnMut(&AttemptSlot, &DispatchContextV1) -> anyhow::Result<UserLaunchRequest> + Send>;

/// Independent proof that an attempt's launch request, process tree, worker transactions and
/// restoration are all settled. It is never derived from the attempt's own claims or results.
pub trait SettlementWitness: Send {
    fn settled(&mut self, dispatch: &File, context: &DispatchContextV1) -> anyhow::Result<bool>;
}

/// Terminates the attempt's own game process, and only that one, on cancellation or timeout.
/// Implementations must refuse to signal anything they cannot attribute to this attempt.
pub trait OwnedTerminator: Send {
    fn terminate_owned(
        &mut self,
        dispatch: &File,
        context: &DispatchContextV1,
    ) -> anyhow::Result<()>;
}

/// Starts an attempt through the authenticated user manager instead of spawning Steam directly.
/// Both parts are supplied by the caller: the manager port and the fixed-request preparer.
pub struct TransientLauncher {
    pub manager: Box<dyn UserManagerPort + Send>,
    pub prepare: PrepareRequest,
}

const APP_ID: &str = "1091500";
const MAX_PROC_ENTRIES: usize = 65_536;
const MAX_COMM_READ: usize = 130;
const MAX_USER_COMM: usize = 15;

/// The oldest desktop-idle reading that still admits a launch.
const IDLE_FRESHNESS: Duration = Duration::from_secs(3);

fn launch_window_open(intent: &super::ResearchIntentV1, now: std::time::SystemTime) -> bool {
    now.duration_since(std::time::UNIX_EPOCH)
        .is_ok_and(|elapsed| {
            elapsed.as_secs() >= intent.issued_unix_seconds
                && elapsed.as_secs() < intent.deadline_unix_seconds
        })
}
/// The launched client never inherits the controller's privileges: it is started by the user
/// manager as a transient unit that sets `NoNewPrivileges`, an empty capability bounding set and
/// no ambient capabilities (pinned by the launcher's tests). The controller itself legitimately
/// holds observation capabilities, so only root is refused here.
fn launcher_is_unprivileged() -> bool {
    crate::syscall::geteuid() != 0
}

/// Measures the free bytes of the filesystem holding a path.
pub type FreeBytes = fn(&Path) -> std::io::Result<u64>;

const MAX_GAME_EVIDENCE_BYTES: u64 = 65_536;

/// Independent evidence that a process of this user is a game: a Windows-style command-line argument
/// (`*.exe` or a drive path), or a non-zero `SteamGameId`/`SteamAppId` in its environment. A process
/// that vanished is no evidence; a command line that cannot be read for another reason refuses.
pub(super) fn looks_like_foreign_game(process_dir: &Path, uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let owned = match std::fs::metadata(process_dir) {
        Ok(metadata) => metadata.uid() == uid,
        Err(error) => return error.kind() != std::io::ErrorKind::NotFound,
    };
    if !owned {
        return false;
    }
    let read = |name: &str| -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        File::open(process_dir.join(name))?
            .take(MAX_GAME_EVIDENCE_BYTES)
            .read_to_end(&mut bytes)?;
        Ok(bytes)
    };
    match read("cmdline") {
        Ok(cmdline) => {
            let windows = cmdline.split(|byte| *byte == 0).any(|arg| {
                let lower = arg.to_ascii_lowercase();
                lower.ends_with(b".exe")
                    || (lower.len() > 2 && lower[1] == b':' && lower[2] == b'\\')
            });
            if windows {
                return true;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    }
    // An unreadable environment (a non-dumpable process) is not evidence on its own.
    read("environ").is_ok_and(|environ| {
        environ.split(|byte| *byte == 0).any(|entry| {
            [b"SteamGameId=".as_slice(), b"SteamAppId=".as_slice()]
                .iter()
                .any(|key| {
                    entry.strip_prefix(*key).is_some_and(|value| {
                        !value.is_empty() && value.iter().any(|digit| *digit != b'0')
                    })
                })
        })
    })
}

include!("steam_port_prefilter.rs");

pub fn launch_argv() -> Vec<String> {
    [
        "steam",
        "-applaunch",
        APP_ID,
        "--launcher-skip",
        "-benchmark",
    ]
    .map(str::to_owned)
    .to_vec()
}

pub trait ResultProbe {
    /// Prepare for a new launch (for example snapshot the native results directory).
    fn begin(&mut self, arm: super::ProtonSource) -> anyhow::Result<()>;
    /// As `begin`, for an initialization attempt (no measurement, settings file possibly not created yet).
    fn begin_initialization(&mut self, arm: super::ProtonSource) -> anyhow::Result<()> {
        self.begin(arm)
    }
    fn poll(&mut self) -> GameState;
    fn game_process(&self) -> Option<super::action_child::ChildTarget> {
        None
    }
    fn loaded_runtime_now(&mut self) -> Option<super::loaded_runtime::LoadedRuntime> {
        None
    }
}

pub struct ProductionSteamPort<R: ResultProbe> {
    idle_at: Option<Instant>,
    input_idle_at: Option<Instant>,
    compositor_lost: bool,
    idle_recheck: Option<IdleRecheck>,
    pub proc_root: PathBuf,
    pub study_compat_data: PathBuf,
    pub study_root: PathBuf,
    pub steamapps: PathBuf,
    pub proton_manifest: PathBuf,
    expected_client: SteamClientIdentity,
    pub tools: Vec<(super::ProtonSource, PathBuf)>,
    pub probe: R,
    dispatch: Option<(File, DispatchContextV1)>,
    unsettled: bool,
    /// Read once more right after the slow health verification, immediately before dispatch (A46-06).
    dispatch_recheck: Option<super::steam_host::DispatchRecheck>,
    /// Settlement of the process tree was proven but the attempt's GPU health could not be settled clean.
    health_unresolved: bool,
    transient: Option<TransientLauncher>,
    witness: Option<Box<dyn SettlementWitness>>,
    terminator: Option<Box<dyn OwnedTerminator>>,
    gpu: Option<GpuGuard>,
    /// A production port refuses to run without a GPU health guard. Only unit-test builds start without
    /// the requirement (the bypass is a compile-time property of the test build, not a runtime flag).
    gpu_required: bool,
    /// Free bytes the study filesystem must keep before a launch (`None`: not enforced).
    disk_reserve: Option<(u64, FreeBytes)>,
    /// The campaign directory name (the first 16 hex of the campaign intent digest). A child study's
    /// attempts live below it, in `studies/<study>/dispatch`, never in a directory of their own.
    campaign_dir: Option<String>,
    settle_window: Duration,
    /// When the settlement window of the stop in progress closes (set by its first `stop_step`).
    stop_deadline: Option<Instant>,
    /// The wall clock the authorization window is judged against. Only a test build ever replaces it.
    wall_clock: fn() -> std::time::SystemTime,
}

impl<R: ResultProbe> ProductionSteamPort<R> {
    pub fn new(
        study_compat_data: PathBuf,
        study_root: PathBuf,
        steamapps: PathBuf,
        proton_manifest: PathBuf,
        expected_client: SteamClientIdentity,
        tools: Vec<(super::ProtonSource, PathBuf)>,
        probe: R,
    ) -> Self {
        Self {
            idle_at: None,
            input_idle_at: None,
            compositor_lost: false,
            idle_recheck: None,
            proc_root: PathBuf::from("/proc"),
            wall_clock: std::time::SystemTime::now,
            study_compat_data,
            study_root,
            steamapps,
            proton_manifest,
            expected_client,
            tools,
            probe,
            dispatch: None,
            unsettled: false,
            dispatch_recheck: None,
            health_unresolved: false,
            transient: None,
            witness: None,
            terminator: None,
            gpu: None,
            gpu_required: !cfg!(test),
            disk_reserve: None,
            campaign_dir: None,
            settle_window: Duration::ZERO,
            stop_deadline: None,
        }
    }

    /// The bounded, exact-owner cleanup used by `stop`; without one nothing is ever signalled.
    /// Name the campaign directory that child studies' dispatch directories live below.
    pub fn with_campaign_dir(mut self, name: String) -> Self {
        self.campaign_dir = Some(name);
        self
    }

    /// Test builds judge the authorization window against a fixed clock.
    #[cfg(test)]
    pub(super) fn with_wall_clock(mut self, clock: fn() -> std::time::SystemTime) -> Self {
        self.wall_clock = clock;
        self
    }

    pub fn with_owned_terminator(mut self, terminator: Box<dyn OwnedTerminator>) -> Self {
        self.terminator = Some(terminator);
        self
    }

    /// The independent witness that may clear `unsettled`; without one the port never settles.
    pub fn with_settlement_witness(mut self, witness: Box<dyn SettlementWitness>) -> Self {
        self.witness = Some(witness);
        self
    }

    /// Make the GPU guard mandatory even in a test build (the production default).
    #[cfg(test)]
    pub fn require_gpu_guard(mut self) -> Self {
        self.gpu_required = true;
        self
    }

    /// Refuse to start a game within a cooldown of a GPU hang or reset, and abort a running attempt
    /// that coincides with one. Without a probe the guard is off.
    pub fn with_gpu_reset_probe(
        mut self,
        probe: Box<dyn GpuResetProbe>,
        state_dir: PathBuf,
    ) -> Self {
        self.gpu = Some(GpuGuard::new(probe, state_dir));
        self
    }

    /// Require a valid GPU configuration-qualification receipt for admission (needs the health guard).
    pub fn with_gpu_qualification(mut self, gate: super::gpu_qualification::Gate) -> Self {
        self.gpu = self.gpu.take().map(|guard| guard.with_qualification(gate));
        self
    }

    /// Require this many free bytes on the study filesystem (measured by `free_bytes`) before a
    /// launch; an unreadable measurement withholds the launch.
    pub fn with_disk_reserve(mut self, min_free_bytes: u64, free_bytes: FreeBytes) -> Self {
        self.disk_reserve = Some((min_free_bytes, free_bytes));
        self
    }

    fn disk_reserve_ok(&self) -> bool {
        self.disk_reserve.is_none_or(|(minimum, free_bytes)| {
            free_bytes(&self.study_root).is_ok_and(|free| free >= minimum)
        })
    }

    /// How long `stop` keeps sweeping and re-checking while the attempt is unsettled. A launch that
    /// was in flight when the attempt was aborted starts its processes seconds later; they are
    /// found and stopped inside this window instead of being left to run.
    pub fn with_settle_window(mut self, window: Duration) -> Self {
        self.settle_window = window;
        self
    }

    /// Launch through the user manager rather than a direct child spawn.
    pub fn with_transient_launcher(mut self, launcher: TransientLauncher) -> Self {
        self.transient = Some(launcher);
        self
    }

    /// The manager-owned launch. Once a request may have been sent the port stays unsettled, and
    /// only a verified refusal (nothing sent, nothing pending) clears it again.
    #[cfg(test)]
    fn start_unit(
        &mut self,
        dispatch: File,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<()> {
        let request = self.prepare_request(slot, context)?;
        self.submit_prepared(dispatch, context, request)
    }

    /// The manager request, built before the final freshness checks: preparation can be slow, so it must not sit between
    /// those checks and the submit (A47-05). Nothing has been sent, so a failure here is a plain refusal.
    pub(super) fn prepare_request(
        &mut self,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<UserLaunchRequest> {
        let launcher = self
            .transient
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no transient launcher configured"))?;
        (launcher.prepare)(slot, context)
    }

    pub(super) fn submit_prepared(
        &mut self,
        dispatch: File,
        context: &DispatchContextV1,
        request: UserLaunchRequest,
    ) -> anyhow::Result<()> {
        let launcher = self
            .transient
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no transient launcher configured"))?;
        self.unsettled = true;
        self.dispatch = Some((dispatch.try_clone()?, context.clone()));
        // The durable launch records and the manager authentication are slower than the checks made before them, so the
        // idle age and the authorization window are judged once more inside the transaction, with nothing slow between
        // that reading and the send (A48-04).
        let (idle_at, intent, clock) = (self.idle_at, context.intent.clone(), self.wall_clock);
        let still_idle = self.idle_recheck.clone();
        let mut last_check = move || {
            LaunchFailure::require(
                idle_at.is_some_and(|at| at.elapsed() <= IDLE_FRESHNESS)
                    && still_idle.as_ref().is_none_or(|still| still()),
                Class::Environment,
                "DesktopIdleExpired",
            )?;
            LaunchFailure::require(
                launch_window_open(&intent, clock()),
                Class::Resource,
                "AuthorizationExpiredBeforeLaunch",
            )?;
            Ok(())
        };
        let result =
            launch_through_manager(&mut *launcher.manager, &dispatch, &request, &mut last_check);
        if matches!(&result, Err(error) if error.downcast_ref::<LaunchUnresolved>().is_none()) {
            self.unsettled = false;
            self.dispatch = None;
        }
        result
    }

    fn idle_is_fresh(&self) -> bool {
        self.idle_at
            .is_some_and(|at| at.elapsed() <= IDLE_FRESHNESS)
    }

    /// No user input recently, whatever idle inhibitors exist. A launched game holds its own
    /// inhibitor, so this, not the combined admission signal, decides whether the user returned.
    fn user_input_idle_is_fresh(&self) -> bool {
        self.input_idle_at
            .is_some_and(|at| at.elapsed() <= Duration::from_secs(3))
    }

    fn steam_and_prefilter_clear(&self) -> bool {
        let uid = crate::syscall::geteuid();
        let Ok(libraries) = super::discover_steam_libraries(&self.steamapps, uid) else {
            return false;
        };
        let Ok(inventory) = super::inspect_proton_inventory(
            &self.proton_manifest,
            &self.steamapps,
            &libraries,
            uid,
        ) else {
            return false;
        };
        let Some(observed) = inventory.steam_client else {
            return false;
        };
        if observed != self.expected_client {
            return false;
        }
        observed
            .process
            .as_ref()
            .is_some_and(|client| !host_has_game_or_foreign_steam(&self.proc_root, client, uid))
    }

    /// The launch passes `HOME` and `XDG_RUNTIME_DIR` explicitly to the transient unit, read from
    /// the attested Steam client, so the controller's own environment is never inherited and is
    /// not compared. What must hold is that Steam's session paths can be read and are valid.
    fn steam_session_paths_verified(&self) -> bool {
        let Some(client) = self.expected_client.process.as_ref() else {
            return false;
        };
        super::session_env::read_session_paths(&self.proc_root, client, crate::syscall::geteuid())
            .is_ok()
    }

    fn open_dispatch(
        &self,
        slot: &AttemptSlot,
        context: &DispatchContextV1,
    ) -> anyhow::Result<File> {
        let uid = crate::syscall::geteuid();
        anyhow::ensure!(
            context.slot == *slot
                && context.intent.uid == uid
                && context.intent.steam_client == self.expected_client,
            "dispatch context mismatch"
        );
        let digest = context.intent.digest()?;
        anyhow::ensure!(slot.study_sha256 == digest, "dispatch study mismatch");
        let path = super::dispatch_context::attempt_path(
            &context.intent,
            &digest,
            self.campaign_dir.as_deref(),
            slot,
        )?;
        let root = File::from(crate::syscall::open_dir_no_symlinks(&self.study_root)?);
        let meta = root.metadata()?;
        let expected = context
            .intent
            .study_root
            .ok_or_else(|| anyhow::anyhow!("study root is not frozen"))?;
        anyhow::ensure!(
            meta.uid() == uid
                && meta.mode() & 0o077 == 0
                && meta.dev() == expected.device
                && meta.ino() == expected.inode,
            "study root changed"
        );
        let mut dir = root;
        for component in &path {
            dir = File::from(crate::syscall::openat_dir_nofollow(dir.as_fd(), component)?);
            let meta = dir.metadata()?;
            anyhow::ensure!(
                meta.uid() == uid && meta.mode() & 0o077 == 0,
                "untrusted dispatch ancestry"
            );
        }
        Ok(dir)
    }
}

impl<R: ResultProbe> SteamPort for ProductionSteamPort<R> {
    fn observe_idle_recheck(&mut self, recheck: Option<IdleRecheck>) {
        self.idle_recheck = recheck;
    }

    fn observe_desktop_idle(&mut self, idle_at: Option<Instant>) {
        self.idle_at = idle_at;
    }

    fn observe_user_input_idle(&mut self, input_idle_at: Option<Instant>) {
        self.input_idle_at = input_idle_at;
    }

    fn observe_compositor_lost(&mut self, lost: bool) {
        // Latched for the campaign: it also stops the gaps between attempts and the dedicated slots.
        self.compositor_lost |= lost;
    }

    fn health_blocked(&mut self) -> bool {
        self.compositor_lost
            || self
                .gpu
                .as_ref()
                .map_or(self.gpu_required, GpuGuard::blocked)
            || !crate::daemon::health::SystemHealthMonitor::new(
                crate::daemon::health::SystemHealthProbeRoot {
                    proc_root: self.proc_root.clone(),
                    sys_root: PathBuf::from("/sys"),
                    disk_path: self.study_root.clone(),
                },
                Default::default(),
            )
            .probe()
            .ok_for_apply
    }

    /// Fail closed: with no health guard there is no machine-check evidence, so owned CPU pressure is withheld.
    fn cpu_pressure_withheld(&mut self) -> bool {
        self.gpu
            .as_mut()
            .is_none_or(GpuGuard::cpu_pressure_withheld)
    }
    fn game_process(&mut self) -> Option<super::action_child::ChildTarget> {
        self.probe.game_process()
    }
    fn loaded_runtime_now(&mut self) -> Option<super::loaded_runtime::LoadedRuntime> {
        self.probe.loaded_runtime_now()
    }

    fn safe_window(&mut self) -> bool {
        let quiet = self
            .gpu
            .as_mut()
            .map_or(!self.gpu_required, GpuGuard::quiet_for_admission);
        quiet
            && self.disk_reserve_ok()
            && !self.unsettled
            && self.idle_is_fresh()
            && launcher_is_unprivileged()
            && self.steam_and_prefilter_clear()
            && self.steam_session_paths_verified()
            && self.idle_is_fresh()
    }

    fn tool_dir(&mut self, slot: &AttemptSlot) -> anyhow::Result<PathBuf> {
        self.tools
            .iter()
            .find(|(source, _)| *source == slot.arm)
            .map(|(_, path)| path.clone())
            .ok_or_else(|| anyhow::anyhow!("no verified installation for the scheduled arm"))
    }

    fn study_cache_root(&self) -> Option<PathBuf> {
        Some(self.study_root.join("cache"))
    }

    fn display_sha256(&mut self) -> Option<String> {
        let display = super::display_state::current(crate::syscall::geteuid()).ok()?;
        display.sha256().ok()
    }
    fn study_compat_data(&self) -> PathBuf {
        self.study_compat_data.clone()
    }

    fn library_paths(&self) -> (PathBuf, PathBuf) {
        (self.steamapps.clone(), self.proton_manifest.clone())
    }

    fn set_dispatch_recheck(&mut self, recheck: Option<super::steam_host::DispatchRecheck>) {
        self.dispatch_recheck = recheck;
    }

    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()> {
        self.launch_checked(slot, context)
    }

    fn state(&mut self) -> GameState {
        // The GPU cause outranks a lost desktop observation: a reset kills the compositor, and the
        // interruption it causes must not hide it.
        if self
            .gpu
            .as_mut()
            .is_some_and(GpuGuard::reset_during_attempt)
        {
            return GameState::GpuReset;
        }
        if self.compositor_lost {
            return GameState::CompositorLost;
        }
        if !self.user_input_idle_is_fresh() {
            return GameState::DesktopInterrupted;
        }
        let Some((dir, context)) = self.dispatch.as_ref() else {
            return GameState::IdentityMismatch;
        };
        // Authenticated dispatcher records establish this attempt's launch ancestry. Steam's
        // dispatcher may exit while the game keeps running, so a recorded dispatcher that is no
        // longer alive must not hide the game: the independent observer still has to attribute
        // the exact game process and result before anything completes.
        let mut recorded = false;
        for verb in [SteamVerb::WaitForExitAndRun, SteamVerb::Run] {
            let path = format!(
                "/proc/self/fd/{}/dispatcher-{}.json",
                dir.as_raw_fd(),
                verb.as_steam_argument()
            );
            match std::fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return GameState::IdentityMismatch,
                Ok(_) => match inspect_dispatcher_start(dir, context, verb, &self.proc_root) {
                    Ok(Some(_) | None) => recorded = true,
                    Err(_) => return GameState::IdentityMismatch,
                },
            }
        }
        if recorded {
            self.probe.poll()
        } else {
            GameState::Starting
        }
    }

    fn stop_step(&mut self) -> super::steam_host::StopStep {
        use super::steam_host::StopStep;
        let deadline = *self
            .stop_deadline
            .get_or_insert_with(|| Instant::now() + self.settle_window);
        self.stop_once();
        if !self.unsettled && self.health_unresolved {
            self.stop_deadline = None;
            StopStep::Unsettled
        } else if !self.unsettled {
            self.stop_deadline = None;
            StopStep::Settled
        } else if Instant::now() >= deadline {
            self.stop_deadline = None;
            StopStep::Unsettled
        } else {
            StopStep::Pending
        }
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        let deadline = Instant::now() + self.settle_window;
        loop {
            self.stop_once();
            if !self.unsettled || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        anyhow::ensure!(
            !self.unsettled,
            "Cyberpunk process-tree settlement is unverified"
        );
        anyhow::ensure!(
            !self.health_unresolved,
            "the attempt's GPU health settlement is unresolved"
        );
        Ok(())
    }
}

#[path = "steam_port_launch.rs"]
mod launch;

impl<R: ResultProbe> ProductionSteamPort<R> {
    /// One cleanup and witness pass; it clears `unsettled` only when the witness proves settlement.
    fn stop_once(&mut self) {
        // Cleanup is best effort and exact-owner only. A refusal or failure leaves the port
        // unsettled; it never makes the attempt look settled.
        if self.unsettled
            && let (Some(terminator), Some((dir, context))) =
                (self.terminator.as_mut(), self.dispatch.as_ref())
            && let Err(error) = terminator.terminate_owned(dir, context)
        {
            log::warn!("owned cleanup did not complete: {error:#}");
        }
        // Only an independent witness clears the flag. Native output, an exited launcher or a
        // missing observation never does; a failing witness leaves the port unsettled.
        if self.unsettled
            && let (Some(witness), Some((dir, context))) =
                (self.witness.as_mut(), self.dispatch.as_ref())
            && witness
                .settled(dir, context)
                .map_err(|error| log::warn!("completion witness could not observe: {error:#}"))
                .unwrap_or(false)
        {
            self.unsettled = false;
            // Settled: seal the durable marker only if the health check over the attempt is clean.
            if let Some(guard) = self.gpu.as_mut()
                && guard.seal_attempt() == super::gpu_health::Seal::Unresolved
            {
                self.health_unresolved = true;
            }
        }
    }
}

#[cfg(test)]
#[path = "steam_port_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "steam_port_prefilter_tests.rs"]
mod prefilter_tests;
