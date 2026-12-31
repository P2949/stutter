//! The supervised execution engine: baseline and treatment arms in a counterbalanced sequence,
//! each one a fresh `stutter game-run` execution under the process supervisor, with independent
//! capture directories, kernel GPU-health checks and resumable immutable results.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    frames::{FrameMetrics, metric_value, metrics},
    health::gpu_faults_since,
    manifest::{ABORT_ON_UNREADABLE_LOG, Arm, Manifest},
    outcome::{PairResult, RunFacts, Verdict, classify},
};
use crate::{
    evidence_bundle::sha256::sha256_hex,
    owned_study::{host::HostState, run_watched},
    process::supervisor::{ExecutionPolicy, Outcome},
};

/// A treatment this runner knows how to apply to an owned process, without privilege.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Candidate {
    /// Pin the workload to a CPU list with `taskset`.
    Taskset(String),
    /// Run the workload under `gamemoderun`: an opaque, whole-profile comparison of GameMode on
    /// against off. The effect is the profile's as a whole, never a per-knob attribution, and it
    /// gives the baseline no GameMode at all.
    GameMode,
}

pub fn parse_candidate(text: &str) -> Option<Candidate> {
    if text == "gamemode" {
        return Some(Candidate::GameMode);
    }
    let list = text.strip_prefix("taskset:")?;
    (!list.is_empty()
        && list
            .bytes()
            .all(|byte| byte.is_ascii_digit() || byte == b',' || byte == b'-'))
    .then(|| Candidate::Taskset(list.to_owned()))
}

/// Everything recorded about one execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Execution {
    pub slot: u32,
    pub pair: u32,
    pub arm: String,
    pub exit: String,
    pub frames: usize,
    pub metrics: std::collections::BTreeMap<String, f64>,
    pub gpu_faults: Vec<String>,
    pub gpu_health_observed: bool,
    /// `Cpus_allowed_list` as the workload started. A pinned treatment that does not show the CPUs asked for is not
    /// a measurement of that treatment.
    #[serde(default)]
    pub allowed_cpus: Option<String>,
    /// What `gamemoded -s` said from inside the workload; `None` when it said neither.
    #[serde(default)]
    pub gamemode_active: Option<bool>,
}

fn arm_name(arm: Arm) -> &'static str {
    match arm {
        Arm::Baseline => "baseline",
        Arm::Treatment => "treatment",
    }
}

fn cpu_set(list: &str) -> Option<std::collections::BTreeSet<u32>> {
    let mut cpus = std::collections::BTreeSet::new();
    for part in list.split(',') {
        let (low, high) = part.split_once('-').unwrap_or((part, part));
        let (low, high): (u32, u32) = (low.parse().ok()?, high.parse().ok()?);
        if low > high || high >= 4096 {
            return None;
        }
        cpus.extend(low..=high);
    }
    Some(cpus)
}

/// Whether a pair shows the treatment it claims. GameMode must be read as active under the treatment and not under
/// the baseline: without that, two identical arms would pass for a comparison.
fn treatment_applied(
    candidate: Option<&Candidate>,
    baseline: &Execution,
    treatment: &Execution,
) -> bool {
    match candidate {
        Some(Candidate::Taskset(list)) => treatment
            .allowed_cpus
            .as_deref()
            .and_then(cpu_set)
            .is_some_and(|got| cpu_set(list) == Some(got)),
        Some(Candidate::GameMode) => {
            treatment.gamemode_active == Some(true) && baseline.gamemode_active != Some(true)
        }
        None => false,
    }
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Run in front of the workload, in both arms: records the CPUs the kernel actually allows the process it becomes.
const AFFINITY_WITNESS: &str = r#"grep ^Cpus_allowed_list: /proc/$$/status > "$0"; gamemoded -s >> "$0" 2>/dev/null; exec "$@""#;

/// The argv of one execution: the wrapper, then the optional treatment prefix, then the workload.
pub fn execution_argv(
    stutter_bin: &Path,
    capture_root: &Path,
    manifest: &Manifest,
    arm: Arm,
    candidate: &Candidate,
    witness: &Path,
) -> Vec<String> {
    let mut argv = vec![
        stutter_bin.display().to_string(),
        "game-run".into(),
        "--capture-root".into(),
        capture_root.display().to_string(),
        "--mangohud".into(),
        "--".into(),
    ];
    if arm == Arm::Treatment {
        match candidate {
            Candidate::Taskset(list) => {
                argv.extend(["taskset".into(), "-c".into(), list.clone()]);
            }
            Candidate::GameMode => argv.push("gamemoderun".into()),
        }
    }
    argv.extend([
        "sh".into(),
        "-c".into(),
        AFFINITY_WITNESS.into(),
        witness.display().to_string(),
    ]);
    argv.extend(manifest.command.iter().cloned());
    argv
}

fn newest_log(capture_root: &Path) -> Option<PathBuf> {
    let mut logs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for capture in fs::read_dir(capture_root).ok()?.flatten() {
        for file in fs::read_dir(capture.path()).ok()?.flatten() {
            let name = file.file_name().into_string().ok()?;
            if name.ends_with(".csv") && !name.contains("summary") {
                logs.push((file.metadata().ok()?.modified().ok()?, file.path()));
            }
        }
    }
    logs.sort();
    logs.pop().map(|(_, path)| path)
}

fn execute_one(
    manifest: &Manifest,
    stutter_bin: &Path,
    out: &Path,
    slot: u32,
    candidate: &Candidate,
    gpu_faults: GpuLog<'_>,
    host_idle: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<(Execution, Option<FrameMetrics>)> {
    let arm = manifest.arm_at(slot);
    let capture_root = out.join("captures").join(format!("slot-{slot:03}"));
    // Owner-only: `stutter game-run` refuses a capture root that others can enter.
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .recursive(true)
        .create(&capture_root)?;
    let witness = std::path::absolute(out.join(format!("slot-{slot:03}.affinity")))?;
    match fs::remove_file(&witness) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let argv = execution_argv(
        stutter_bin,
        &capture_root,
        manifest,
        arm,
        candidate,
        &witness,
    );
    let mut command = Command::new(&argv[0]);
    command.args(&argv[1..]).current_dir(out);
    let measured = Duration::from_secs(manifest.warmup_seconds + manifest.measure_seconds);
    // MangoHud stops and flushes its log at the end of the measured window; game-run appends the
    // output folder and per-frame interval to this.
    command.env(
        "MANGOHUD_CONFIG",
        format!("log_duration={}", measured.as_secs()),
    );
    let mut policy = ExecutionPolicy::bounded(if manifest.time_boxed {
        measured + Duration::from_secs(4)
    } else {
        Duration::from_secs(manifest.timeout_seconds)
    });
    policy.tee = false;
    let started = now_unix();
    // A game that starts while the slot runs ends it; the slot then counts as started and is not run again.
    let look = || match host_idle() {
        Ok(()) => HostState::Safe,
        Err(error) => HostState::Busy(format!("{error:#}")),
    };
    let (run, stopped) = run_watched(command, policy, &look, &AtomicBool::new(false));
    if let Some(why) = stopped {
        anyhow::bail!("BLOCKED: stopped while slot {slot} was running: {why}");
    }
    let run = run.context("supervised execution")?;
    let exit = match &run.outcome {
        Outcome::Exited(status) => format!("exited:{}", status.code().unwrap_or(-1)),
        Outcome::TimedOut if manifest.time_boxed => "ended_by_deadline".to_owned(),
        Outcome::TimedOut => "timed_out".to_owned(),
        Outcome::Cancelled => "cancelled".to_owned(),
    };
    fs::write(
        out.join(format!("slot-{slot:03}.log")),
        format!("{}\n{}", run.stdout, run.stderr),
    )?;
    let faults = gpu_faults(started);
    let parsed = newest_log(&capture_root)
        .and_then(|log| fs::read_to_string(log).ok())
        .and_then(|csv| metrics(&csv, manifest.warmup_seconds as f64 * 1000.0));
    let mut values = std::collections::BTreeMap::new();
    if let Some(parsed) = &parsed {
        for name in std::iter::once(&manifest.primary.name)
            .chain(manifest.guardrails.iter().map(|guard| &guard.metric.name))
        {
            if let Some(value) = metric_value(name, parsed) {
                values.insert(name.clone(), value);
            }
        }
    }
    let witnessed = fs::read_to_string(&witness).unwrap_or_default();
    Ok((
        Execution {
            slot,
            pair: slot / 2,
            arm: arm_name(arm).to_owned(),
            exit,
            frames: parsed.as_ref().map_or(0, |parsed| parsed.frames),
            metrics: values,
            gpu_health_observed: faults.is_some(),
            gpu_faults: faults.unwrap_or_default(),
            allowed_cpus: witnessed
                .lines()
                .find(|line| line.starts_with("Cpus_allowed_list:"))
                .and_then(|line| line.split_whitespace().nth(1).map(str::to_owned)),
            gamemode_active: if witnessed.contains("gamemode is inactive") {
                Some(false)
            } else {
                witnessed.contains("gamemode is active").then_some(true)
            },
        },
        parsed,
    ))
}

/// The outcome of a whole run.
#[derive(Debug, Serialize)]
pub struct RunReport {
    pub manifest_digest: String,
    pub executions: usize,
    pub verdict: Verdict,
}

/// Runs, or resumes, the manifest's comparison. A slot whose result file exists is not repeated, so
/// a crash costs at most the interrupted execution, and nothing is ever re-run to chase a result.
/// `require_gpu_health`: refuse to call a run clean when the kernel log could not be read.
#[cfg(test)]
pub fn run(
    manifest_path: &Path,
    out: &Path,
    stutter_bin: &Path,
    require_gpu_health: bool,
) -> anyhow::Result<RunReport> {
    run_guarded(manifest_path, out, stutter_bin, require_gpu_health, &|| {
        Ok(())
    })
}

/// `host_idle` is asked before every slot and an error starts nothing further.
/// How the kernel log is asked for GPU faults since a time: `None` when it cannot be read.
pub type GpuLog<'a> = &'a dyn Fn(u64) -> Option<Vec<String>>;

pub fn run_guarded(
    manifest_path: &Path,
    out: &Path,
    stutter_bin: &Path,
    require_gpu_health: bool,
    host_idle: &dyn Fn() -> anyhow::Result<()>,
) -> anyhow::Result<RunReport> {
    run_with_gpu_log(
        manifest_path,
        out,
        stutter_bin,
        require_gpu_health,
        host_idle,
        &gpu_faults_since,
        &std::thread::sleep,
    )
}

/// `run_guarded` with the kernel-log reader supplied, so GPU health can be shown unknown without a real journal.
pub fn run_with_gpu_log(
    manifest_path: &Path,
    out: &Path,
    stutter_bin: &Path,
    require_gpu_health: bool,
    host_idle: &dyn Fn() -> anyhow::Result<()>,
    gpu_log: GpuLog<'_>,
    pause: &dyn Fn(Duration),
) -> anyhow::Result<RunReport> {
    let manifest: Manifest = serde_json::from_slice(&fs::read(manifest_path)?)
        .with_context(|| format!("{} is not a manifest", manifest_path.display()))?;
    manifest.validate()?;
    let require_gpu_health = require_gpu_health || blocks_unreadable_log(&manifest);
    let digest = manifest.frozen_digest()?;
    let binary_hash = sha256_hex(&fs::read(stutter_bin).context("read the stutter binary")?);
    ensure!(
        binary_hash == manifest.binary_sha256,
        "the stutter binary hash {binary_hash} differs from the frozen manifest {}",
        manifest.binary_sha256
    );
    let Some(candidate) = parse_candidate(&manifest.candidate) else {
        // An unsupported treatment is a blocked cohort, recorded rather than guessed at.
        fs::create_dir_all(out)?;
        let facts = RunFacts {
            blocked: Some(format!(
                "candidate {:?} has no unprivileged runner",
                manifest.candidate
            )),
            ..RunFacts::default()
        };
        let verdict = classify(&manifest, &facts, &[]);
        fs::write(
            out.join("verdict.json"),
            serde_json::to_string_pretty(&verdict)?,
        )?;
        return Ok(RunReport {
            manifest_digest: digest,
            executions: 0,
            verdict,
        });
    };
    if !Path::new("/proc").exists()
        || (std::env::var_os("WAYLAND_DISPLAY").is_none()
            && std::env::var_os("DISPLAY").is_none()
            && manifest.command.iter().any(|arg| arg.contains("vkcube")))
    {
        bail!(
            "vkcube needs a display session (WAYLAND_DISPLAY or DISPLAY); this cohort is BlockedResource"
        );
    }
    fs::create_dir_all(out)?;
    let frozen = out.join("manifest.json");
    match fs::read(&frozen) {
        Ok(existing) => ensure!(
            serde_json::from_slice::<Manifest>(&existing)?.frozen_digest()? == digest,
            "{} holds a different manifest: a changed manifest is a different study",
            out.display()
        ),
        // Only an absent manifest may be frozen: an unreadable one is never overwritten.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            publish(&frozen, &serde_json::to_string_pretty(&manifest)?)?;
        }
        Err(error) => return Err(error).context("read the frozen manifest"),
    }
    let mut executions = Vec::new();
    for slot in 0..manifest.max_pairs * 2 {
        let result_path = out.join(format!("slot-{slot:03}.json"));
        match fs::read_to_string(&result_path) {
            Ok(text) => {
                let recorded = serde_json::from_str::<Execution>(&text)?;
                // The abort rule outlives the process: a rerun does not continue past a recorded fault.
                let fault = !recorded.gpu_faults.is_empty();
                executions.push(recorded);
                if fault {
                    break;
                }
                continue;
            }
            // A slot that cannot be read may have run: it is not run again.
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("read {}", result_path.display()));
            }
            Err(_) => {}
        }
        ensure!(
            !require_gpu_health || gpu_log(now_unix()).is_some(),
            "the kernel log cannot be read, so GPU health is unknown; nothing is started"
        );
        host_idle()?;
        // The pinned binary is checked for the slot that runs it, not only at the start.
        ensure!(
            sha256_hex(&fs::read(stutter_bin).context("read the stutter binary")?)
                == manifest.binary_sha256,
            "the stutter binary changed during the study; nothing further is started"
        );
        // The frozen cooldown separates one measurement from the next; the first slot has nothing before it.
        if slot > 0 && manifest.cooldown_seconds > 0 {
            pause(Duration::from_secs(manifest.cooldown_seconds));
        }
        // Written before anything runs: a host that dies mid-slot leaves it without a result.
        let started_path = out.join(format!("slot-{slot:03}.started"));
        ensure!(
            !started_path.try_exists()?,
            "slot {slot} was started and left no result; this study cannot be resumed"
        );
        publish(&started_path, "")?;
        let (execution, _) = execute_one(
            &manifest,
            stutter_bin,
            out,
            slot,
            &candidate,
            gpu_log,
            host_idle,
        )?;
        publish(&result_path, &serde_json::to_string_pretty(&execution)?)?;
        let fault = !execution.gpu_faults.is_empty();
        executions.push(execution);
        if fault {
            break;
        }
    }
    let report = assemble(&manifest, &executions, require_gpu_health);
    fs::write(
        out.join("verdict.json"),
        serde_json::to_string_pretty(&report)?,
    )?;
    Ok(RunReport {
        manifest_digest: digest,
        executions: executions.len(),
        verdict: report,
    })
}

/// A record that is either whole or absent.
fn publish(path: &Path, text: &str) -> anyhow::Result<()> {
    let partial = path.with_extension("partial");
    let mut file = fs::File::create(&partial)?;
    std::io::Write::write_all(&mut file, text.as_bytes())?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    Ok(())
}

fn blocks_unreadable_log(manifest: &Manifest) -> bool {
    manifest
        .abort_rules
        .iter()
        .any(|rule| rule == ABORT_ON_UNREADABLE_LOG)
}

/// Pairs the executions and classifies them by the frozen manifest.
pub fn assemble(
    manifest: &Manifest,
    executions: &[Execution],
    require_gpu_health: bool,
) -> Verdict {
    let fault = executions
        .iter()
        .flat_map(|e| e.gpu_faults.first())
        .next()
        .cloned();
    let require_gpu_health = require_gpu_health || blocks_unreadable_log(manifest);
    let unobserved = require_gpu_health && executions.iter().any(|e| !e.gpu_health_observed);
    let names: Vec<&str> = manifest
        .guardrails
        .iter()
        .map(|g| g.metric.name.as_str())
        .collect();
    let mut pairs = Vec::new();
    let mut damaged = false;
    let candidate = parse_candidate(&manifest.candidate);
    for pair in 0..manifest.max_pairs {
        let of = |arm: &str| executions.iter().find(|e| e.pair == pair && e.arm == arm);
        let (Some(base), Some(treat)) = (of("baseline"), of("treatment")) else {
            continue;
        };
        let value = |e: &Execution, name: &str| e.metrics.get(name).copied();
        let row = (|| {
            Some(PairResult {
                baseline_primary: value(base, &manifest.primary.name)?,
                treatment_primary: value(treat, &manifest.primary.name)?,
                baseline_guardrails: names
                    .iter()
                    .map(|n| value(base, n))
                    .collect::<Option<_>>()?,
                treatment_guardrails: names
                    .iter()
                    .map(|n| value(treat, n))
                    .collect::<Option<_>>()?,
            })
        })();
        // A failed or killed run is not a measurement, even if it left frames behind.
        let completed = |e: &Execution| matches!(e.exit.as_str(), "exited:0" | "ended_by_deadline");
        match row {
            Some(row)
                if completed(base)
                    && completed(treat)
                    && base.frames > 0
                    && treat.frames > 0
                    && treatment_applied(candidate.as_ref(), base, treat) =>
            {
                pairs.push(row);
            }
            _ => damaged = true,
        }
    }
    let facts = RunFacts {
        engineering_correct: !damaged && !pairs.is_empty(),
        safety_fault: fault,
        blocked: unobserved
            .then(|| "the kernel log could not be read, so GPU health was not observed".to_owned()),
    };
    classify(manifest, &facts, &pairs)
}
