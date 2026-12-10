//! Launching validation work. Executable paths derive from the authorization (repository +
//! pinned digests), never from a request; children drop to the campaign UID with a fixed
//! minimal capability set before `exec`.
use std::{
    fs,
    os::unix::{ffi::OsStringExt, fs::PermissionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::{
    authorization::Denial,
    credentials::{CapabilitySet, Identity, drop_all_privileges, profiling_capabilities},
    model::{Authorization, Envelope, ErrorCode, Request},
    secure_output, sys,
};

mod helpers;
pub(crate) use helpers::rewrite_privileged_plan;
use helpers::{campaign_dir, contain_end, recording_attempt};
#[cfg(test)]
pub(crate) use helpers::{contain_end_for_test, reap_group};
pub use helpers::{
    newest_csv, plan_live_suite, plan_recording, plan_scheduler_burst, plan_workload_overhead,
    service_bin_dir, stutter_path, stutter_source_path, suite_capabilities, verify_pinned,
    verify_target, xtask_path, xtask_source_path,
};

/// Longest a single suite may run before the runner kills it.
const SUITE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// One immutable combined stdout/stderr budget for each privileged-runner action.
const ACTION_LOG_CAP: usize = 16 * 1024 * 1024;
/// SCHED_FIFO priority of the controlled contender (matches the manual `chrt -f 50`).
const BURST_PRIORITY: i32 = 50;

fn failure(message: impl Into<String>) -> Denial {
    (ErrorCode::ExecutionFailed, message.into())
}

/// A fully derived launch: nothing in it was chosen by the caller beyond typed parameters.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlannedCommand {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub attempt_dir: PathBuf,
    pub raw: PathBuf,
    pub path_env: String,
    /// `CARGO_HOME` for builds: `HOME` is the attempt directory, so offline builds would find no
    /// registry without it.
    pub cargo_home: Option<PathBuf>,
}

pub trait ActionExecutor: Send + Sync {
    /// Signals the active bounded action to stop; it must not start unrelated work.
    fn request_cancel(&self) {}

    fn bounded_service(
        &self,
        _auth: &Authorization,
        _action: crate::model::BoundedServiceAction,
    ) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "bounded service actions are not available".to_owned(),
        ))
    }
    fn live_suite(&self, auth: &Authorization, envelope: &Envelope) -> Result<Value, Denial>;
    fn scheduler_burst(&self, auth: &Authorization, envelope: &Envelope) -> Result<Value, Denial>;
    /// Recording of a campaign-owned target; unsupported unless an executor provides it.
    fn recording(&self, _auth: &Authorization, _envelope: &Envelope) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "recording is not available".to_owned(),
        ))
    }
    /// Starts the campaign's pinned privileged autotune worker; unsupported unless provided.
    fn start_privileged_worker(&self, _auth: &Authorization) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "the privileged autotune worker is not available".to_owned(),
        ))
    }
    /// Issues an offline-authorization receipt; unsupported unless an executor provides it.
    fn issue_offline_receipt(
        &self,
        _auth: &Authorization,
        _scope: crate::model::ReceiptScope,
        _lifetime_seconds: u64,
    ) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "offline receipts are not available".to_owned(),
        ))
    }
    fn stop_privileged_worker(&self, _auth: &Authorization) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "the privileged autotune worker is not available".to_owned(),
        ))
    }
    /// Overhead suite against a registered workload.
    fn workload_overhead(
        &self,
        _auth: &Authorization,
        _envelope: &Envelope,
    ) -> Result<Value, Denial> {
        Err((
            ErrorCode::Unsupported,
            "workload overhead is not available".to_owned(),
        ))
    }
}

/// The real executor. `drop_to_owner` is on for the root service; tests without root run the
/// same code path with it off (ids unchanged) and assert on the resulting process state.
pub struct SystemExecutor {
    pub drop_to_owner: bool,
    /// Root-owned directory holding the privileged worker's socket (never a user-writable one).
    pub worker_dir: PathBuf,
    worker: std::sync::Mutex<Option<std::process::Child>>,
    cancellation: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

/// How long the worker may take to create its socket.
const WORKER_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// The fixed socket of a campaign's privileged worker.
pub fn worker_socket_path(worker_dir: &Path, auth: &Authorization) -> PathBuf {
    worker_dir.join(format!("worker-{}.sock", auth.campaign_id))
}

/// The privileged worker launch: the pinned stutter binary and a socket the runner derived.
pub fn plan_privileged_worker(auth: &Authorization, worker_dir: &Path) -> PlannedCommand {
    let socket = worker_socket_path(worker_dir, auth);
    PlannedCommand {
        program: stutter_path(auth),
        args: vec![
            "privileged-worker".to_owned(),
            "--socket".to_owned(),
            socket.to_string_lossy().into_owned(),
        ],
        cwd: PathBuf::from(&auth.repository),
        attempt_dir: worker_dir.to_path_buf(),
        raw: socket,
        path_env: auth.path_env.clone(),
        cargo_home: None,
    }
}

impl SystemExecutor {
    pub fn new(drop_to_owner: bool, worker_dir: PathBuf) -> Self {
        Self {
            drop_to_owner,
            worker_dir,
            worker: std::sync::Mutex::new(None),
            cancellation: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    fn identity(&self, auth: &Authorization) -> Option<Identity> {
        self.drop_to_owner.then_some(Identity {
            uid: auth.owner_uid,
            gid: auth.owner_gid,
        })
    }

    /// Creates `dir` (and any missing parents below the campaign directory) owned by the
    /// campaign user, so the unprivileged suite can write into it.
    fn prepare_dir(&self, auth: &Authorization, dir: &Path) -> Result<(), Denial> {
        let base = campaign_dir(auth);
        let relative = dir
            .strip_prefix(&base)
            .map_err(|_| failure("output directory escapes the campaign directory"))?;
        let owner = self
            .drop_to_owner
            .then_some((auth.owner_uid, auth.owner_gid));
        secure_output::prepare_directory(&base, relative, owner)
            .map_err(|error| failure(format!("prepare output directory: {error}")))
    }

    fn command(plan: &PlannedCommand) -> Command {
        let mut command = Command::new(&plan.program);
        command
            .args(&plan.args)
            .current_dir(&plan.cwd)
            .env_clear()
            .env("PATH", &plan.path_env)
            .env("HOME", &plan.attempt_dir)
            .stdin(Stdio::null())
            // Its own group, so a timeout or the end of the run can end every descendant.
            .process_group(0);
        if let Some(cargo_home) = &plan.cargo_home {
            command.env("CARGO_HOME", cargo_home);
        }
        command
    }
}

impl SystemExecutor {
    /// Runs a planned command to completion as the campaign user with `capabilities`, logging
    /// into the attempt directory. Shared by every privileged action that waits for a child.
    fn run_planned(
        &self,
        auth: &Authorization,
        plan: &PlannedCommand,
        label: &str,
        capabilities: crate::credentials::CapabilitySet,
        timeout: Duration,
        delegated_leaf: Option<&Path>,
    ) -> Result<Value, Denial> {
        if self.cancellation.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(failure("campaign action was cancelled before launch"));
        }
        let owned_plan = if self.drop_to_owner {
            crate::service::pin_authorized_binaries(auth)?;
            rewrite_privileged_plan(auth, plan)?
        } else {
            plan.clone()
        };
        let plan = &owned_plan;
        self.prepare_dir(auth, &plan.attempt_dir)?;
        let logs = plan.attempt_dir.join("logs");
        self.prepare_dir(auth, &logs)?;
        let log_path = logs.join(format!("{label}.log"));
        let base = campaign_dir(auth);
        let relative_log = log_path
            .strip_prefix(&base)
            .map_err(|_| failure("log path escapes the campaign directory"))?;
        let owner = self
            .drop_to_owner
            .then_some((auth.owner_uid, auth.owner_gid));
        let log = secure_output::create_exclusive_file(&base, relative_log, owner)
            .map_err(|error| failure(format!("create log: {error}")))?;
        let mut command = Self::command(plan);
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        // Without a suite-delegated leaf every action runs in a fresh kernel-owned cgroup, so a
        // detached (setsid) or environment-cleared descendant cannot outlive the action. There is
        // no process-group-only fallback: no containment, no command.
        let mut owned = if delegated_leaf.is_none() {
            let cgroup = crate::containment::OwnedCgroup::prepare()
                .map_err(|error| failure(format!("cannot contain {label}: {error:#}")))?;
            cgroup.attach(&mut command).map_err(|error| {
                failure(format!("cannot attach {label} to its cgroup: {error}"))
            })?;
            Some(cgroup)
        } else {
            None
        };
        let attach = delegated_leaf
            .map(|leaf| {
                std::ffi::CString::new(leaf.join("cgroup.procs").into_os_string().into_vec())
                    .map_err(|_| failure("the delegated cgroup path contains a NUL byte"))
            })
            .transpose()?;
        crate::credentials::restrict_child_in_cgroup(
            &mut command,
            self.identity(auth),
            capabilities,
            attach,
        );
        let mut child = command
            .spawn()
            .map_err(|error| failure(format!("could not start {label}: {error}")))?;
        let capture = crate::bounded_log::BoundedLog::start(
            log,
            child
                .stdout
                .take()
                .ok_or_else(|| failure("missing stdout pipe"))?,
            child
                .stderr
                .take()
                .ok_or_else(|| failure("missing stderr pipe"))?,
            ACTION_LOG_CAP,
        );
        let capture = match capture {
            Ok(capture) => capture,
            Err(error) => {
                let _ = contain_end(owned.as_mut(), &mut child);
                return Err(failure(format!("could not capture {label}: {error}")));
            }
        };
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| failure(error.to_string()))?
            {
                break status;
            }
            if started.elapsed() > timeout {
                let contained = contain_end(owned.as_mut(), &mut child);
                let log_status = capture.finish();
                return Err(failure(format!(
                    "{label} exceeded its time limit and its owned cgroup was terminated; containment: {contained:?}; log: {log_status:?}"
                )));
            }
            if self.cancellation.load(std::sync::atomic::Ordering::SeqCst) {
                let contained = contain_end(owned.as_mut(), &mut child);
                let log_status = capture.finish();
                return Err(failure(format!(
                    "{label} was cancelled and its owned execution tree was terminated; containment: {contained:?}; log: {log_status:?}"
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        // A descendant that outlived the main process is still part of this run.
        let contained = contain_end(owned.as_mut(), &mut child);
        capture
            .finish()
            .map_err(|error| failure(format!("{label}: {error}")))?;
        contained
            .map_err(|error| failure(format!("{label}: containment not proven: {error:#}")))?;
        Ok(json!({
            "action": label,
            "exit_code": status.code(),
            "raw": plan.raw.strip_prefix(&auth.repository).unwrap_or(&plan.raw).to_string_lossy(),
        }))
    }
}

impl ActionExecutor for SystemExecutor {
    fn request_cancel(&self) {
        self.cancellation
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    fn bounded_service(
        &self,
        auth: &Authorization,
        action: crate::model::BoundedServiceAction,
    ) -> Result<Value, Denial> {
        crate::service::execute(auth, action)
    }
    fn start_privileged_worker(&self, auth: &Authorization) -> Result<Value, Denial> {
        let mut slot = self
            .worker
            .lock()
            .map_err(|_| failure("worker state is poisoned"))?;
        if let Some(child) = slot.as_mut()
            && child
                .try_wait()
                .map_err(|e| failure(e.to_string()))?
                .is_none()
        {
            let socket = worker_socket_path(&self.worker_dir, auth);
            return Ok(json!({"socket": socket, "pid": child.id(), "already_running": true}));
        }
        verify_pinned(&stutter_path(auth), &auth.stutter_sha256)?;
        let plan = plan_privileged_worker(auth, &self.worker_dir);
        let plan = if self.drop_to_owner {
            crate::service::pin_authorized_binaries(auth)?;
            rewrite_privileged_plan(auth, &plan)?
        } else {
            plan
        };
        let socket = plan.raw.clone();
        crate::secure_output::prepare_socket_parent(&socket, auth.owner_uid)
            .map_err(|e| failure(format!("prepare worker socket: {e}")))?;
        // Runs with the runner's own identity (root): the whole point is the privileged writes.
        let mut command = Self::command(&plan);
        command
            .env("HOME", &self.worker_dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = command
            .spawn()
            .map_err(|e| failure(format!("could not start the privileged worker: {e}")))?;
        let started = Instant::now();
        while !socket.exists() {
            if child
                .try_wait()
                .map_err(|e| failure(e.to_string()))?
                .is_some()
                || started.elapsed() > WORKER_READY_TIMEOUT
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failure("the privileged worker did not create its socket"));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
            .map_err(|e| failure(format!("chmod socket: {e}")))?;
        if self.drop_to_owner {
            std::os::unix::fs::chown(&socket, Some(auth.owner_uid), Some(auth.owner_gid))
                .map_err(|e| failure(format!("chown socket: {e}")))?;
        }
        let pid = child.id();
        *slot = Some(child);
        Ok(json!({"socket": socket, "pid": pid, "already_running": false}))
    }

    fn issue_offline_receipt(
        &self,
        auth: &Authorization,
        scope: crate::model::ReceiptScope,
        lifetime_seconds: u64,
    ) -> Result<Value, Denial> {
        let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .map_err(|error| failure(format!("boot id: {error}")))?;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let path = crate::receipt::write_receipt(
            Path::new(crate::install::STATE_ROOT),
            &auth.campaign_id,
            auth.owner_uid,
            &[scope.name()],
            &boot_id,
            now,
            lifetime_seconds,
        )
        .map_err(|error| failure(format!("could not write the receipt: {error}")))?;
        Ok(json!({"receipt": path, "scope": scope.name(), "expires_unix": now + lifetime_seconds}))
    }

    fn stop_privileged_worker(&self, auth: &Authorization) -> Result<Value, Denial> {
        let mut slot = self
            .worker
            .lock()
            .map_err(|_| failure("worker state is poisoned"))?;
        let stopped = slot.take().is_some_and(|mut child| {
            let _ = child.kill();
            let _ = child.wait();
            true
        });
        if let Err(error) = crate::secure_output::remove_owned_socket(
            &worker_socket_path(&self.worker_dir, auth),
            auth.owner_uid,
        ) {
            return Err(failure(format!("remove worker socket: {error}")));
        }
        Ok(json!({"stopped": stopped}))
    }

    fn live_suite(&self, auth: &Authorization, envelope: &Envelope) -> Result<Value, Denial> {
        let Request::ExecuteLiveSuite {
            suite, mutation, ..
        } = &envelope.body
        else {
            return Err((
                ErrorCode::InvalidArgument,
                "not a live-suite request".to_owned(),
            ));
        };
        let plan = plan_live_suite(auth, envelope)?;
        verify_pinned(&xtask_path(auth), &auth.xtask_sha256)?;
        verify_pinned(&stutter_path(auth), &auth.stutter_sha256)?;
        let leaf = if mutation.is_some_and(|m| m.needs_delegated_cgroup()) {
            // A subtree left by a crashed runner may still hold escaped descendants: end and
            // prove it empty before it is reused.
            crate::delegation::contain_end(Path::new("/sys/fs/cgroup"), &auth.campaign_id)
                .map_err(|e| failure(format!("stale delegated subtree not cleared: {e}")))?;
            let owner = self
                .drop_to_owner
                .then_some((auth.owner_uid, auth.owner_gid));
            let leaf =
                crate::delegation::prepare(Path::new("/sys/fs/cgroup"), &auth.campaign_id, owner)
                    .map_err(|e| failure(format!("could not delegate a cgroup subtree: {e}")))?;
            // The independent reaper exists before any suite process can: if the runner dies, the
            // kernel still ends the whole subtree. No reaper, no suite.
            match crate::delegation::DelegatedReaper::start(
                Path::new("/sys/fs/cgroup"),
                &auth.campaign_id,
            ) {
                Ok(reaper) => Some((leaf, reaper)),
                Err(error) => {
                    let _ = crate::delegation::contain_end(
                        Path::new("/sys/fs/cgroup"),
                        &auth.campaign_id,
                    );
                    return Err(failure(format!(
                        "could not start the delegated-subtree reaper: {error:#}"
                    )));
                }
            }
        } else {
            None
        };
        let capabilities = profiling_capabilities(suite.needs_scheduler_priority());
        let result = self.run_planned(
            auth,
            &plan,
            suite.xtask_name(),
            capabilities,
            SUITE_TIMEOUT,
            leaf.as_ref().map(|(leaf, _)| leaf.as_path()),
        );
        let Some((_, reaper)) = leaf else {
            return result;
        };
        // Every exit path ends the whole delegated subtree; a failure here fails the run.
        let cleanup =
            crate::delegation::contain_end(Path::new("/sys/fs/cgroup"), &auth.campaign_id);
        reaper.finish();
        match (result, cleanup) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(error)) => Err(failure(format!(
                "{}: delegated subtree containment not proven: {error}",
                suite.xtask_name()
            ))),
            (Err(denial), Ok(())) => Err(denial),
            (Err((code, message)), Err(error)) => Err((
                code,
                format!("{message}; delegated subtree containment also failed: {error}"),
            )),
        }
    }

    fn recording(&self, auth: &Authorization, envelope: &Envelope) -> Result<Value, Denial> {
        let Request::ExecuteRecording {
            target_pid,
            target_starttime_ticks,
            seconds,
            capture,
            ..
        } = &envelope.body
        else {
            return Err((
                ErrorCode::InvalidArgument,
                "not a recording request".to_owned(),
            ));
        };
        verify_target(
            Path::new("/proc"),
            *target_pid,
            *target_starttime_ticks,
            auth.owner_uid,
        )?;
        verify_pinned(&stutter_path(auth), &auth.stutter_sha256)?;
        let capture_dir = campaign_dir(auth)
            .join("attempts")
            .join(&envelope.task_id)
            .join(format!("{:04}", recording_attempt(&envelope.body)))
            .join("captures")
            .join(format!("{capture:04}"));
        let mangohud = crate::process::newest_csv(&capture_dir.join("mangohud"));
        let plan = plan_recording(auth, envelope, mangohud.as_deref())?;
        // `stutter record` creates its output directory itself and refuses an existing one.
        self.prepare_dir(auth, plan.raw.parent().unwrap_or(&plan.attempt_dir))?;
        self.run_planned(
            auth,
            &plan,
            "record",
            profiling_capabilities(false),
            Duration::from_secs(*seconds + 120),
            None,
        )
    }

    fn workload_overhead(
        &self,
        auth: &Authorization,
        envelope: &Envelope,
    ) -> Result<Value, Denial> {
        let plan = plan_workload_overhead(auth, envelope)?;
        verify_pinned(&xtask_path(auth), &auth.xtask_sha256)?;
        verify_pinned(&stutter_path(auth), &auth.stutter_sha256)?;
        self.run_planned(
            auth,
            &plan,
            "overhead-workload",
            profiling_capabilities(false),
            SUITE_TIMEOUT,
            None,
        )
    }

    fn scheduler_burst(&self, auth: &Authorization, envelope: &Envelope) -> Result<Value, Denial> {
        let Request::ExecuteSchedulerBurst { cpu, seconds, .. } = &envelope.body else {
            return Err((
                ErrorCode::InvalidArgument,
                "not a scheduler-burst request".to_owned(),
            ));
        };
        let (cpu, seconds) = (*cpu, *seconds);
        let plan = plan_scheduler_burst(auth, envelope)?;
        let plan = if self.drop_to_owner {
            crate::service::pin_authorized_binaries(auth)?;
            rewrite_privileged_plan(auth, &plan)?
        } else {
            plan
        };
        verify_pinned(&xtask_path(auth), &auth.xtask_sha256)?;
        let mut command = Self::command(&plan);
        command.stdout(Stdio::null()).stderr(Stdio::null());
        // While still privileged: pin to the target CPU and take SCHED_FIFO priority. Both
        // persist across the id/capability drop and the exec that follow.
        // SAFETY: the closure only performs raw syscalls (async-signal-safe), as `pre_exec`
        // requires after fork.
        unsafe {
            command.pre_exec(move || {
                sys::pin_to_cpu(cpu)?;
                sys::set_fifo_priority(BURST_PRIORITY)
            });
        }
        drop_all_privileges(&mut command, self.identity(auth));
        let mut child = command
            .spawn()
            .map_err(|error| failure(format!("could not start the scheduler burst: {error}")))?;
        let pid = child.id();
        let cancellation = std::sync::Arc::clone(&self.cancellation);
        // The helper ends itself after `seconds`; this thread reaps it and kills a straggler.
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(seconds + 5);
            while Instant::now() < deadline {
                if cancellation.load(std::sync::atomic::Ordering::SeqCst) {
                    helpers::reap_group(&mut child, Duration::from_millis(100));
                    return;
                }
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        });
        Ok(json!({"pid": pid, "cpu": cpu, "seconds": seconds}))
    }
}
