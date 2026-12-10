//! Typed command planning and process/file helpers used by the privileged runner.
use stutter_core::hash::sha256_hex;

use super::*;

pub fn plan_live_suite(
    auth: &Authorization,
    envelope: &Envelope,
) -> Result<PlannedCommand, Denial> {
    let Request::ExecuteLiveSuite {
        suite,
        attempt,
        seconds,
        rounds,
        benefit,
        mutation,
    } = &envelope.body
    else {
        return Err((
            ErrorCode::InvalidArgument,
            "not a live-suite request".to_owned(),
        ));
    };
    let attempt_dir = campaign_dir(auth)
        .join("attempts")
        .join(&envelope.task_id)
        .join(format!("{attempt:04}"));
    let raw = attempt_dir.join("raw");
    let mut args = vec![
        "live-acceptance".to_owned(),
        suite.xtask_name().to_owned(),
        "--stutter-bin".to_owned(),
        stutter_path(auth).to_string_lossy().into_owned(),
        "--out".to_owned(),
        raw.to_string_lossy().into_owned(),
    ];
    if let Some(seconds) = seconds {
        args.extend(["--seconds".to_owned(), seconds.to_string()]);
    }
    if let Some(rounds) = rounds {
        args.extend(["--rounds".to_owned(), rounds.to_string()]);
    }
    if let Some(mutation) = mutation {
        args.extend(["--mutation".to_owned(), mutation.as_str().to_owned()]);
    }
    if let Some(spec) = benefit {
        args.extend([
            "--scenario".to_owned(),
            spec.scenario.as_str().to_owned(),
            "--pair".to_owned(),
            spec.pair.to_string(),
            "--order".to_owned(),
            if spec.baseline_first {
                "baseline-first"
            } else {
                "candidate-first"
            }
            .to_owned(),
        ]);
    }
    Ok(PlannedCommand {
        program: xtask_path(auth),
        args,
        cwd: PathBuf::from(&auth.repository),
        attempt_dir,
        raw,
        path_env: auth.path_env.clone(),
        cargo_home: None,
    })
}

pub fn plan_scheduler_burst(
    auth: &Authorization,
    envelope: &Envelope,
) -> Result<PlannedCommand, Denial> {
    let Request::ExecuteSchedulerBurst {
        burst_ms,
        period_ms,
        seconds,
        ..
    } = &envelope.body
    else {
        return Err((
            ErrorCode::InvalidArgument,
            "not a scheduler-burst request".to_owned(),
        ));
    };
    let attempt_dir = campaign_dir(auth).join("burst").join(&envelope.request_id);
    Ok(PlannedCommand {
        program: xtask_path(auth),
        args: vec![
            "live-burst".to_owned(),
            "--burst-ms".to_owned(),
            burst_ms.to_string(),
            "--period-ms".to_owned(),
            period_ms.to_string(),
            "--seconds".to_owned(),
            seconds.to_string(),
        ],
        cwd: PathBuf::from(&auth.repository),
        raw: attempt_dir.join("unused"),
        attempt_dir,
        path_env: auth.path_env.clone(),
        cargo_home: None,
    })
}

/// Executes typed actions. A trait so the server can be tested without root or real suites.
pub fn suite_capabilities(needs_scheduler_priority: bool) -> CapabilitySet {
    profiling_capabilities(needs_scheduler_priority)
}

pub(super) fn recording_attempt(request: &Request) -> u32 {
    match request {
        Request::ExecuteRecording { attempt, .. } => *attempt,
        _ => 0,
    }
}

/// The newest `*.csv` in `dir` (the MangoHud log of the run that just started).
pub fn newest_csv(dir: &Path) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "csv"))
        .filter_map(|path| Some((path.metadata().ok()?.modified().ok()?, path)))
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// A recording may only observe a process owned by the campaign user whose start time matches
/// exactly: the runner never attaches to an arbitrary or replaced process.
pub fn verify_target(
    proc_root: &Path,
    pid: u32,
    starttime_ticks: u64,
    owner_uid: u32,
) -> Result<(), Denial> {
    let refuse = |why: String| Err((ErrorCode::InvalidArgument, why));
    let dir = proc_root.join(pid.to_string());
    let stat = fs::read_to_string(dir.join("stat")).map_err(|_| {
        (
            ErrorCode::InvalidArgument,
            format!("process {pid} does not exist"),
        )
    })?;
    // Field 22 (after the parenthesized comm, which may itself contain spaces and parentheses).
    let actual = stat
        .rsplit_once(')')
        .and_then(|(_, rest)| rest.split_whitespace().nth(19))
        .and_then(|value| value.parse::<u64>().ok());
    if actual != Some(starttime_ticks) {
        return refuse(format!(
            "process {pid} has a different start time: it was replaced"
        ));
    }
    let status = fs::read_to_string(dir.join("status")).unwrap_or_default();
    let uids = status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .map(|rest| {
            rest.split_whitespace()
                .map(|v| v.parse::<u32>().ok())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    // Real and effective uid must both be the campaign user's.
    if uids.len() < 2 || uids[0] != Some(owner_uid) || uids[1] != Some(owner_uid) {
        return refuse(format!("process {pid} is not owned by the campaign user"));
    }
    Ok(())
}

pub fn plan_recording(
    auth: &Authorization,
    envelope: &Envelope,
    mangohud_log: Option<&Path>,
) -> Result<PlannedCommand, Denial> {
    let Request::ExecuteRecording {
        attempt,
        capture,
        target_pid,
        seconds,
        probes,
        ..
    } = &envelope.body
    else {
        return Err((
            ErrorCode::InvalidArgument,
            "not a recording request".to_owned(),
        ));
    };
    let attempt_dir = campaign_dir(auth)
        .join("attempts")
        .join(&envelope.task_id)
        .join(format!("{attempt:04}"));
    let raw = attempt_dir
        .join("captures")
        .join(format!("{capture:04}"))
        .join("raw");
    let mut args = vec![
        "record".to_owned(),
        "--tree-pid".to_owned(),
        target_pid.to_string(),
        "--duration".to_owned(),
        seconds.to_string(),
        "--summary-ms".to_owned(),
        "250".to_owned(),
        "--out-dir".to_owned(),
        raw.to_string_lossy().into_owned(),
        // Heavy GPU/IO scenarios overflow the default wakeup map and count replaced entries as
        // drops; every recording of a campaign uses the same larger one.
        "--ebpf-wakeup-map-factor".to_owned(),
        "16".to_owned(),
    ];
    let probe_flags: &[&str] = match probes {
        crate::model::RecordProbes::Core => &[
            "--no-hwmon",
            "--no-cpu-freq",
            "--no-faults",
            "--no-block-io",
            "--no-stat-wait",
        ],
        crate::model::RecordProbes::Corpus { .. } => &[
            "--hwmon",
            "--block-io",
            "--no-cpu-freq",
            "--no-faults",
            "--no-stat-wait",
        ],
    };
    args.extend(probe_flags.iter().map(|flag| (*flag).to_owned()));
    if let crate::model::RecordProbes::Corpus { irq: Some(irq) } = probes {
        args.extend([
            "--irq-latency".to_owned(),
            "--irq".to_owned(),
            irq.to_string(),
        ]);
    }
    if let Some(log) = mangohud_log {
        args.extend([
            "--mangohud-log".to_owned(),
            log.to_string_lossy().into_owned(),
        ]);
    }
    Ok(PlannedCommand {
        program: stutter_path(auth),
        args,
        cwd: PathBuf::from(&auth.repository),
        attempt_dir,
        raw,
        path_env: auth.path_env.clone(),
        cargo_home: None,
    })
}

pub fn plan_workload_overhead(
    auth: &Authorization,
    envelope: &Envelope,
) -> Result<PlannedCommand, Denial> {
    let Request::ExecuteWorkloadOverhead {
        workload,
        attempt,
        seconds,
        rounds,
        work_units,
    } = &envelope.body
    else {
        return Err((
            ErrorCode::InvalidArgument,
            "not a workload-overhead request".to_owned(),
        ));
    };
    let attempt_dir = campaign_dir(auth)
        .join("attempts")
        .join(&envelope.task_id)
        .join(format!("{attempt:04}"));
    let raw = attempt_dir.join("raw");
    let target_dir = campaign_dir(auth).join("workloads/fixed-compile-target");
    let xtask = xtask_path(auth);
    let args = vec![
        "live-acceptance".to_owned(),
        "overhead".to_owned(),
        "--stutter-bin".to_owned(),
        stutter_path(auth).to_string_lossy().into_owned(),
        "--out".to_owned(),
        raw.to_string_lossy().into_owned(),
        "--seconds".to_owned(),
        seconds.to_string(),
        "--rounds".to_owned(),
        rounds.to_string(),
        "--workload-label".to_owned(),
        workload.label().to_owned(),
        "--work-units".to_owned(),
        work_units.to_string(),
        "--".to_owned(),
        xtask.to_string_lossy().into_owned(),
        "validation-campaign".to_owned(),
        "workload".to_owned(),
        "fixed-compile".to_owned(),
        "--cycles".to_owned(),
        work_units.to_string(),
        "--target-dir".to_owned(),
        target_dir.to_string_lossy().into_owned(),
    ];
    Ok(PlannedCommand {
        program: xtask,
        args,
        cwd: PathBuf::from(&auth.repository),
        attempt_dir,
        raw,
        path_env: auth.path_env.clone(),
        cargo_home: owner_cargo_home(auth),
    })
}

/// `<owner home>/.cargo` when the owner's home directory is known and has one.
fn owner_cargo_home(auth: &Authorization) -> Option<PathBuf> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    let cargo = crate::install::home_of(&passwd, auth.owner_uid)?.join(".cargo");
    cargo.is_dir().then_some(cargo)
}

/// Ends every member of the child's own process group (its pid): TERM, a bounded grace, KILL,
/// then reaps the child. Only the group this runner created for the child is ever signalled.
pub(crate) fn reap_group(child: &mut std::process::Child, grace: Duration) {
    let group = child.id();
    let group_alive = || sys::signal_group(group, 0).is_ok();
    let _ = sys::signal_group(group, libc::SIGTERM);
    let deadline = Instant::now() + grace;
    while group_alive() && Instant::now() < deadline {
        // Reaping the main process turns it from a zombie into nothing, so the group can empty.
        let _ = child.try_wait();
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = sys::signal_group(group, libc::SIGKILL);
    let _ = child.wait();
    let settle = Instant::now() + Duration::from_secs(2);
    while group_alive() && Instant::now() < settle {
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Ends the action: the owned cgroup (when there is one) is terminated with a grace period and
/// then killed and verified empty, covering detached descendants; the child's own process group
/// is reaped as before. An error means containment was not proven.
pub(super) fn contain_end(
    owned: Option<&mut crate::containment::OwnedCgroup>,
    child: &mut std::process::Child,
) -> anyhow::Result<()> {
    let result = match owned {
        Some(cgroup) => cgroup
            .terminate(Duration::from_secs(3))
            .and_then(|()| cgroup.finish()),
        None => Ok(()),
    };
    reap_group(child, Duration::from_secs(3));
    result
}

#[cfg(test)]
pub(crate) fn contain_end_for_test(
    owned: &mut crate::containment::OwnedCgroup,
    child: &mut std::process::Child,
) -> anyhow::Result<()> {
    contain_end(Some(owned), child)
}
pub(super) fn campaign_dir(auth: &Authorization) -> PathBuf {
    Path::new(&auth.repository)
        .join(auth.controller.campaign_root())
        .join(&auth.campaign_id)
}

/// The campaign user's own pinned copies (`<campaign>/pinned/`). They are the *source* the root
/// snapshot is made from and what the unprivileged resumed controller runs; no privileged launch
/// executes them, because the user can replace them between a hash check and an exec.
fn source_binary(auth: &Authorization, name: &str) -> PathBuf {
    if auth.controller == crate::model::ControllerKind::ServiceGraduation {
        campaign_dir(auth).join("pinned").join(name)
    } else {
        Path::new(&auth.repository).join("target/debug").join(name)
    }
}

/// The root-owned directory of this service campaign's binaries. Every ancestor is root-owned and
/// not writable by others, so the path cannot be swapped under a verified hash.
pub fn service_bin_dir(auth: &Authorization) -> PathBuf {
    auth.service_bin_root
        .clone()
        .unwrap_or_else(|| PathBuf::from("/var/lib/stutter"))
        .join(format!("service-bin-{}", auth.owner_uid))
        .join(&auth.campaign_id)
}

/// What a campaign plans to execute. The root executor rewrites these paths to protected snapshots
/// immediately before every privileged launch; unprivileged test executors use the source path.
fn pinned_binary(auth: &Authorization, name: &str) -> PathBuf {
    if auth.controller == crate::model::ControllerKind::ServiceGraduation {
        service_bin_dir(auth).join(name)
    } else {
        source_binary(auth, name)
    }
}

fn root_pinned_binary(auth: &Authorization, name: &str) -> PathBuf {
    service_bin_dir(auth).join(name)
}

pub(crate) fn rewrite_privileged_plan(
    auth: &Authorization,
    plan: &PlannedCommand,
) -> Result<PlannedCommand, Denial> {
    let xtask_source = xtask_source_path(auth);
    let stutter_source = stutter_source_path(auth);
    let xtask_pinned = root_pinned_binary(auth, "xtask");
    let stutter_pinned = root_pinned_binary(auth, "stutter");
    let mut rewritten = plan.clone();
    if plan.program == xtask_source || plan.program == xtask_path(auth) {
        rewritten.program = xtask_pinned.clone();
    } else if plan.program == stutter_source || plan.program == stutter_path(auth) {
        rewritten.program = stutter_pinned.clone();
    } else {
        return Err(failure(
            "privileged command is not an authorized campaign binary",
        ));
    }
    for argument in &mut rewritten.args {
        if argument == xtask_source.to_string_lossy().as_ref()
            || argument == xtask_path(auth).to_string_lossy().as_ref()
        {
            *argument = xtask_pinned.to_string_lossy().into_owned();
        } else if argument == stutter_source.to_string_lossy().as_ref()
            || argument == stutter_path(auth).to_string_lossy().as_ref()
        {
            *argument = stutter_pinned.to_string_lossy().into_owned();
        }
    }
    Ok(rewritten)
}

pub fn xtask_source_path(auth: &Authorization) -> PathBuf {
    source_binary(auth, "xtask")
}

pub fn stutter_source_path(auth: &Authorization) -> PathBuf {
    source_binary(auth, "stutter")
}

pub fn xtask_path(auth: &Authorization) -> PathBuf {
    pinned_binary(auth, "xtask")
}

pub fn stutter_path(auth: &Authorization) -> PathBuf {
    pinned_binary(auth, "stutter")
}

/// The pinned binary must still hash to the digest recorded at bootstrap.
pub fn verify_pinned(path: &Path, expected_sha256: &str) -> Result<(), Denial> {
    let bytes =
        fs::read(path).map_err(|error| failure(format!("read {}: {error}", path.display())))?;
    if sha256_hex(&bytes) != expected_sha256 {
        return Err(failure(format!(
            "{} no longer matches its pinned digest; refusing to execute it",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("binary")
        )));
    }
    Ok(())
}
