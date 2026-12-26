//! A short exact-build smoke of the installed production service.
//!
//! It runs against the units the host already has, never installs or replaces one, and answers
//! one question for a release candidate: is the service that is running this exact, immutable
//! binary, with the intended accounts and capabilities, and does it still discover a workload,
//! apply a prepared mutation through the root worker and settle it, then stop and start cleanly
//! with nothing left outstanding? It is not the targeted acceptance (which exercises every fault)
//! and not endurance; it is the short check that a new binary has not broken the installed
//! service.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context, bail, ensure};
use clap::Args;
use evidence::{
    Cursor, Outcome, allowed_lists, fold_outcome, new_records, new_tasks, placement_changed,
    placement_restored,
};
use serde_json::{Value, json};
use session::{Expected, Fixture, SESSION_SECONDS, Session, spawn_fixture};
use units::{exec_start_path, run_text, status_field, unit_checks, unit_properties};

use crate::evidence_metadata::{self as shared, SUITE_PACKAGED_SERVICE_SMOKE, Source};

/// Effective capabilities of the controller: BPF, PERFMON, SYS_RESOURCE, DAC_READ_SEARCH.
const CONTROLLER_CAPS: &str = "000000c001000004";
/// Effective capabilities of the worker: CHOWN, DAC_OVERRIDE, SYS_PTRACE, SYS_NICE.
const WORKER_CAPS: &str = "0000000000880003";

#[derive(Args, Clone, Debug, Eq, PartialEq)]
pub struct SmokeArgs {
    /// SHA-256 (hex) of the release binary this build must be running.
    #[arg(long)]
    pub binary_sha256: String,
    /// The monitored desktop account the controller runs as (default: the invoking user).
    #[arg(long)]
    pub user: Option<String>,
    /// Directory the raw evidence is written to; it must not exist.
    #[arg(long)]
    pub out: PathBuf,
    /// How long to wait for the fixture's experiment to resolve.
    #[arg(long, default_value_t = 180)]
    pub resolve_seconds: u64,
    /// How long the idle controller is observed (CPU, memory, mutations) before the workload starts.
    #[arg(long, default_value_t = 30)]
    pub idle_seconds: u64,
}

#[derive(Debug, Clone)]
struct Check {
    name: String,
    passed: bool,
    detail: String,
}

impl Check {
    fn new(name: &str, passed: bool, detail: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            passed,
            detail: detail.into(),
        }
    }
}

/// Tokens a root ledger holds that have not been restored, and the total it holds.
fn ledger_counts(ledger: &str) -> anyhow::Result<(usize, usize)> {
    let entries: Vec<Value> =
        serde_json::from_str(ledger).context("the token ledger is not JSON")?;
    let outstanding = entries
        .iter()
        .filter(|entry| entry["restored"] != true)
        .count();
    Ok((outstanding, entries.len()))
}

fn ledger(user: &str) -> anyhow::Result<(usize, usize)> {
    let path = format!("/var/lib/stutter/worker-{user}/issued-tokens.json");
    ledger_counts(&run_text("sudo", &["-n", "cat", &path])?)
}

/// Whether `value` names process `pid` anywhere in its token: a restore record's `identity.process_pid` or an affinity
/// plan's `tree_pid`. A thread id or an unrelated number never matches. A token in which any record shows the pid with
/// another start time is about an earlier process, or is ambiguous, and proves nothing about this one.
fn names_process(value: &Value, pid: u32, start: Option<u64>) -> bool {
    named_anywhere(value, pid) && !start.is_some_and(|start| contradicted(value, pid, start))
}

fn named_anywhere(value: &Value, pid: u32) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, inner)| {
            (matches!(key.as_str(), "process_pid" | "tree_pid") && *inner == pid)
                || named_anywhere(inner, pid)
        }),
        Value::Array(items) => items.iter().any(|inner| named_anywhere(inner, pid)),
        _ => false,
    }
}

fn contradicted(value: &Value, pid: u32, start: u64) -> bool {
    match value {
        Value::Object(map) => {
            let named = map.get("process_pid") == Some(&Value::from(pid))
                || map.get("tree_pid") == Some(&Value::from(pid));
            // The worker leaves `process_starttime_ticks` empty, so the start time it does record, that of the thread
            // identified by the pid itself (the process's own), is read as well.
            let recorded = map
                .get("process_starttime_ticks")
                .and_then(Value::as_u64)
                .or_else(|| {
                    (map.get("tid") == Some(&Value::from(pid)))
                        .then(|| map.get("starttime_ticks").and_then(Value::as_u64))
                        .flatten()
                });
            (named && recorded.is_some_and(|have| have != start))
                || map.values().any(|inner| contradicted(inner, pid, start))
        }
        Value::Array(items) => items.iter().any(|inner| contradicted(inner, pid, start)),
        _ => false,
    }
}

/// How many unrestored ledger tokens belong to the fixture process `pid`. An outstanding token of an earlier run or of
/// another process does not make this fixture's transaction outstanding.
fn ledger_outstanding_for(ledger: &str, pid: u32, start: Option<u64>) -> anyhow::Result<usize> {
    let entries: Vec<Value> =
        serde_json::from_str(ledger).context("the token ledger is not JSON")?;
    Ok(entries
        .iter()
        .filter(|entry| entry["restored"] != true && names_process(entry, pid, start))
        .count())
}

fn ledger_for(user: &str, pid: u32, start: Option<u64>) -> anyhow::Result<usize> {
    let path = format!("/var/lib/stutter/worker-{user}/issued-tokens.json");
    ledger_outstanding_for(&run_text("sudo", &["-n", "cat", &path])?, pid, start)
}

fn wait_for(what: &str, seconds: u64, mut condition: impl FnMut() -> bool) -> anyhow::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if condition() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    bail!("timed out waiting for {what}")
}

fn is_active(unit: &str) -> bool {
    unit_properties(unit)
        .is_ok_and(|properties| properties.get("ActiveState").map(String::as_str) == Some("active"))
}

fn is_inactive(unit: &str) -> bool {
    unit_properties(unit).is_ok_and(|properties| {
        properties.get("ActiveState").map(String::as_str) == Some("inactive")
    })
}

pub fn run(root: &Path, args: &SmokeArgs) -> anyhow::Result<()> {
    let outcome = run_inner(root, args);
    if isolation::blocked().is_empty() {
        return outcome;
    }
    // A competing workload was seen: whatever happened, this run is not a product verdict. If the
    // run stopped before writing its evidence, write the blocked evidence now.
    if !args.out.join("result.json").exists() {
        let _ = fs::create_dir_all(&args.out);
        let _ = write_evidence(root, args, &[]);
    }
    bail!(
        "production-smoke BLOCKED (environment, not a product result): {} competing process(es) or busy host, first: {}",
        isolation::blocked().len(),
        isolation::blocked().first().cloned().unwrap_or_default()
    )
}

fn run_inner(root: &Path, args: &SmokeArgs) -> anyhow::Result<()> {
    ensure!(!args.out.exists(), "{} already exists", args.out.display());
    ensure!(
        args.binary_sha256.len() == 64 && args.binary_sha256.bytes().all(|b| b.is_ascii_hexdigit()),
        "--binary-sha256 must be the 64 hex digit SHA-256 of the build under test"
    );
    fs::create_dir_all(&args.out)?;
    // Before anything is measured or mutated: no competing workload, or no test.
    isolation::ensure_quiet("before anything is measured or mutated")?;
    // The fixtures create CPU load. A refusal is said here, with its reason, rather than by a fixture that dies unheard.
    crate::pressure_gate::require_cpu_pressure_allowed("the production smoke's workload fixtures")?;
    let user = match &args.user {
        Some(user) => user.clone(),
        None => run_text("id", &["-un"])?.trim().to_owned(),
    };
    let uid: u32 = run_text("id", &["-u", &user])?.trim().parse()?;
    // Exclusive ownership of the validation session: any fence already there refuses the run (Audit 37 section 2).
    isolation::arm_fence(&user, uid)?;
    let session = Session::begin(&user);
    let denied =
        isolation::deny_all(SESSION_SECONDS).context("start the deny-all validation session")?;
    let started = Instant::now();
    let controller = format!("stutter-autotune-bounded@{user}.service");
    let worker = format!("stutter-privileged-worker@{user}.service");
    let mut checks = Vec::new();

    checks.push(Check::new(
        "root_ledger_readable_through_sudo",
        run_text("sudo", &["-n", "true"]).is_ok(),
        "the root token ledger can only be read through sudo",
    ));
    let controller_properties = unit_properties(&controller)?;
    let worker_properties = unit_properties(&worker)?;
    let socket = session::socket_of(
        worker_properties
            .get("ExecStart")
            .map_or("", String::as_str),
    )
    .context("the worker unit names no --socket: it cannot be asked about its fence")?;
    session::set_worker(socket, uid)?;
    checks.extend(unit_checks(
        "controller",
        &controller_properties,
        &args.binary_sha256,
        &user,
        CONTROLLER_CAPS,
        uid,
        true,
    ));
    checks.extend(unit_checks(
        "worker",
        &worker_properties,
        &args.binary_sha256,
        "root",
        WORKER_CAPS,
        0,
        false,
    ));
    // What Steam would start for a dispatched game is the same build the units run.
    let account = run_text("getent", &["passwd", &user])?;
    let home = account
        .split(':')
        .nth(5)
        .context("the account has no home directory")?;
    checks.push(units::steam_registration_check(
        Path::new(home),
        &args.binary_sha256,
    ));
    // The worker itself must say it enforces the deny-all fence just written. An older worker that
    // ignores the file answers with an error here, and nothing below mutates anything.
    checks.push(match session::acknowledge(&Expected::DenyAll, &denied) {
        Ok(()) => Check::new(
            "worker_acknowledges_the_deny_all_fence",
            true,
            "the running worker reported exactly the deny-all fence that was written",
        ),
        Err(error) => Check::new(
            "worker_acknowledges_the_deny_all_fence",
            false,
            format!("{error:#}"),
        ),
    });
    fs::write(
        args.out.join("unit-state.json"),
        serde_json::to_vec_pretty(&json!({
            "controller": controller_properties,
            "worker": worker_properties,
        }))?,
    )?;

    // Nothing physical starts unless the evidence of it can be written (Audit 37 section 2): the environment capture
    // (rustc, the harness checkout, the deployed binary) is taken now, not discovered missing after the cases.
    let binary = exec_start_path(
        controller_properties
            .get("ExecStart")
            .map_or("", String::as_str),
    )
    .map(PathBuf::from)
    .unwrap_or_else(|| root.join("target/release/stutter"));
    if let Err(error) = shared::capture(
        root,
        &binary,
        SUITE_PACKAGED_SERVICE_SMOKE,
        "controlled_real",
        Source::Checkout,
    )
    .and_then(|environment| shared::write_environment(&args.out, &environment))
    {
        checks.push(Check::new(
            "evidence_prerequisites_before_any_physical_case",
            false,
            format!("{error:#}"),
        ));
    }

    // No mutation case may start unless the running services are exactly the build under test, the fence is
    // acknowledged, the evidence can be written and the root ledger is readable with nothing outstanding.
    let baseline = ledger(&user);
    if let Some(reason) = evidence::pre_mutation_refusal(&checks, &baseline) {
        checks.push(Check::new(
            "nothing_outstanding_before",
            false,
            reason.clone(),
        ));
        checks.push(session.end());
        write_evidence(root, args, &checks)?;
        bail!("refusing every mutation case: {reason}");
    }
    let baseline_entries = baseline.map_or(0, |(_, entries)| entries);
    checks.push(Check::new(
        "nothing_outstanding_before",
        true,
        format!("0 outstanding of {baseline_entries} ledger entries"),
    ));

    // Idle behaviour first: nothing to optimise, so nothing may change and the cost must stay small.
    let history = matrix::history_path(&user);
    let history_start = Cursor::at_end(&history);
    checks.extend(matrix::idle(&controller, &history, args.idle_seconds));

    // Events that must leave the service clean. Every applied case starts the product's 300 second cooldown on the
    // action; one left by an earlier run is waited out before the first case too (Audit 37 section 2), and the session
    // must still have time for the cases after any wait.
    matrix::wait_out_cooldown(&history, started, args.resolve_seconds)?;
    isolation::ensure_quiet("after waiting out the product's cooldown")?;
    checks.extend(matrix::exit_while_applied(
        &args.out,
        &user,
        &history,
        args.resolve_seconds,
    ));
    checks.push(matrix::lifecycle(&user, &controller, &worker));
    matrix::wait_out_cooldown(&history, started, args.resolve_seconds)?;
    checks.extend(matrix::controller_killed_while_applied(
        &args.out,
        &user,
        &controller,
        &history,
        args.resolve_seconds,
    ));
    matrix::wait_out_cooldown(&history, started, args.resolve_seconds)?;

    // A real workload: discovered, a prepared mutation applied through the worker, and settled.
    let mut cursor = Cursor::at_end(&history);
    let cpus = std::thread::available_parallelism().map_or(1, |count| count.get());
    ensure!(cpus >= 4, "the fixture needs at least four CPUs");
    let fixture = spawn_fixture(
        &args.out,
        "StutterAcceptanceGame",
        2,
        args.resolve_seconds + 60,
    )?;
    let pid = fixture.child.id();
    let ticks = isolation::fixture_start_ticks(pid);
    let original = allowed_lists(pid);
    let mut outcome = Outcome::default();
    let mut excerpt = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(args.resolve_seconds);
    let mut changed_while_applied = false;
    while Instant::now() < deadline && outcome.resolution.is_none() {
        let records = new_records(&history, &mut cursor);
        excerpt.extend(
            records
                .iter()
                .filter(|record| record["target"]["root_pid"] == pid)
                .filter(|record| record["decision"]["decision"] != "observed")
                .cloned(),
        );
        fold_outcome(&mut outcome, &records, pid, ticks);
        if outcome.applied
            && outcome.resolution.is_none()
            && placement_changed(&original, &allowed_lists(pid))
        {
            changed_while_applied = true;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    checks.push(Check::new(
        "workload_discovered_and_mutated_through_the_worker",
        outcome.applied,
        format!("applied={}", outcome.applied),
    ));
    checks.push(Check::new(
        "the_mutation_was_physically_applied",
        changed_while_applied,
        format!(
            "the workload's placement was read back as changed while applied: {changed_while_applied} (a resolution alone is not evidence of a physical change)"
        ),
    ));
    checks.push(Check::new(
        "the_experiment_resolved",
        outcome.resolution.is_some(),
        format!("{:?}", outcome.resolution),
    ));
    if outcome.resolution.as_deref() == Some("candidate_reverted") {
        checks.push(Check::new(
            "a_revert_restored_the_original_placement",
            placement_restored(&original, &allowed_lists(pid)),
            format!("{:?} against {:?}", allowed_lists(pid), original),
        ));
    }
    drop(fixture);
    fs::write(
        args.out.join("history-excerpt.jsonl"),
        excerpt
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )?;
    let mut settled = Check::new("tokens_settled_after_the_workload", false, "not settled");
    let _ = wait_for("the root ledger to settle", 60, || {
        ledger(&user).is_ok_and(|(outstanding, _)| outstanding == 0)
    });
    if let Ok((outstanding, entries)) = ledger(&user) {
        settled = Check::new(
            "tokens_settled_after_the_workload",
            // The ledger drops its oldest settled tokens as it records new ones, so its length
            // can fall; what must hold is that nothing is left outstanding.
            outstanding == 0,
            format!("{outstanding} outstanding of {entries} entries (was {baseline_entries})"),
        );
    }
    checks.push(settled);

    checks.push(Check::new(
        "service_remains_active_with_nothing_outstanding",
        is_active(&controller)
            && is_active(&worker)
            && ledger(&user).is_ok_and(|(outstanding, _)| outstanding == 0),
        "both units active and no token outstanding after every case",
    ));
    // The cases restarted both units: each new main process must again run the pinned build.
    checks.extend(units::reattest_after_restarts(
        &[("controller", &controller), ("worker", &worker)],
        &args.binary_sha256,
    ));

    // A competitor that appeared at any point taints the whole run; and whatever the controller
    // changed must have been on a fixture this run started.
    let _ = isolation::ensure_quiet("at the end of the run");
    let audit = isolation::audit_history(&history, &history_start);
    checks.push(isolation::only_fixture_targets(
        &audit,
        &isolation::fixtures(),
    ));
    checks.push(evidence::completeness());
    checks.push(session.end());

    write_evidence(root, args, &checks)
}

fn write_evidence(root: &Path, args: &SmokeArgs, checks: &[Check]) -> anyhow::Result<()> {
    let blocked = isolation::blocked();
    let passed = blocked.is_empty() && checks.iter().all(|check| check.passed);
    let binary = checks
        .iter()
        .find(|check| check.name == "controller_binary_is_immutable")
        .map(|check| PathBuf::from(&check.detail))
        .filter(|path| path.exists())
        .unwrap_or_else(|| root.join("target/release/stutter"));
    let environment = shared::capture(
        root,
        &binary,
        SUITE_PACKAGED_SERVICE_SMOKE,
        "controlled_real",
        Source::Checkout,
    )?;
    shared::write_environment(&args.out, &environment)?;
    let cases: Vec<Value> = checks
        .iter()
        .map(|check| {
            json!({
                "name": check.name,
                "status": if check.passed { "PASS" } else { "FAIL" },
                "detail": check.detail,
            })
        })
        .collect();
    shared::write_result(
        &args.out,
        SUITE_PACKAGED_SERVICE_SMOKE,
        json!({
            "status": if !blocked.is_empty() { "BlockedResource" } else if passed { "PASS" } else { "FAIL" },
            "blocked_by": blocked,
            "evidence_kind": "controlled_real",
            "provenance": {
                "harness_source": "the checkout this harness was built from (environment.json); not the build under test",
                "build_under_test_sha256": args.binary_sha256,
                "build_under_test": "the executable each unit's main process runs, attested through /proc/<pid>/exe",
            },
            "scope": "Exact-build smoke of the installed production bounded service: the running controller and worker execute the pinned immutable binary as the intended accounts with the intended capabilities, a workload fixture is discovered and a prepared mutation is applied through the root worker and settled, and the units restart, stop and start cleanly with no token outstanding.",
            "not_claimed": [
                "every dangerous and service event (the targeted acceptance suite covers those)",
                "extended endurance",
                "boot persistence (checked separately on the production service)",
                "any operation other than cpu_affinity_profile and cgroup_placement",
                "any system-wide operation",
                "real games or real user sessions",
            ],
            "cases": cases,
        }),
    )?;
    println!(
        "production-smoke: {} ({} checks); raw evidence in {}",
        if !blocked.is_empty() {
            "BLOCKED (environment, not a product result)"
        } else if passed {
            "PASS"
        } else {
            "FAIL"
        },
        checks.len(),
        args.out.display()
    );
    if !blocked.is_empty() {
        for reason in blocked.iter().take(5) {
            println!("BLOCKED {reason}");
        }
        if blocked.len() > 5 {
            println!(
                "BLOCKED ... and {} more (all are in result.json)",
                blocked.len() - 5
            );
        }
        bail!(
            "the production smoke was blocked by the environment; it says nothing about the build"
        );
    }
    for check in checks.iter().filter(|check| !check.passed) {
        println!("FAIL {}: {}", check.name, check.detail);
    }
    ensure!(passed, "the production service smoke failed");
    Ok(())
}

mod evidence;
mod fence;
mod isolation;
mod isolation_inert;
#[cfg(test)]
#[path = "production_smoke/isolation_inert_tests.rs"]
mod isolation_inert_tests;
mod matrix;
mod session;
#[cfg(test)]
mod tests;
mod units;
