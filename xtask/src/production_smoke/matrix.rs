//! The production behaviour cases of the smoke: an idle controller, a workload that exits while a
//! mutation is applied, and a controller that dies while a mutation is applied. Each is bounded by
//! its own timeout and none adds a dwell floor.
//!
//! The controller will not apply the same action again for 300 seconds after applying it, whichever
//! workload it was applied to. Every applied case therefore starts that cooldown. The remaining
//! cooldown is read from the history, the daemon state and candidate memory, waited out once per gap, and the gap is used for checks that
//! need no new mutation. Candidate memory is never cleared and the policy is never overridden.
use std::{
    fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::Context;
use serde_json::Value;

use super::{
    Check, Cursor, Outcome, allowed_lists, fold_outcome, is_active, is_inactive, ledger,
    moved_tasks, new_records, new_tasks, placement_changed, placement_restored, root_text,
    run_text, spawn_fixture,
    transaction::{Judgement, Target, interrupt_if_shown, ledger_binds},
    wait_for,
};

/// An idle always-on controller may use at most this share of one core, averaged over the window.
pub(super) const IDLE_CPU_PERCENT_LIMIT: f64 = 5.0;
/// ...and this much resident memory.
pub(super) const IDLE_RSS_KB_LIMIT: u64 = 256 * 1024;
/// The current history file stays within its rotation cap plus one rotation's slack.
pub(super) const HISTORY_BYTES_LIMIT: u64 = 160 * 1024 * 1024;
/// The controller does not apply the same action again for this long after applying it.
pub(super) const ACTION_COOLDOWN_SECONDS: u64 = 300;
/// How much of the history's tail is read to find the last application.
const HISTORY_TAIL_BYTES: u64 = 8 * 1024 * 1024;

// The idle limits are small but not zero, and the history limit sits above the rotation cap.
const _: () = assert!(IDLE_CPU_PERCENT_LIMIT > 0.0 && IDLE_CPU_PERCENT_LIMIT <= 10.0);
const _: () = assert!(IDLE_RSS_KB_LIMIT >= 64 * 1024);
const _: () = assert!(HISTORY_BYTES_LIMIT > 128 * 1024 * 1024);

pub(super) fn cpu_percent(ticks: u64, clock_ticks_per_second: u64, seconds: f64) -> f64 {
    ticks as f64 / clock_ticks_per_second as f64 / seconds * 100.0
}

/// Decisions that change state. Everything else (`observed`, `noop`, `cooldown_entered`, ...) is
/// policy activity: the controller deciding, not acting.
pub(super) fn is_state_changing(decision: &str) -> bool {
    matches!(
        decision,
        "candidate_applied"
            | "candidate_started"
            | "candidate_kept"
            | "candidate_reverted"
            | "restored"
    )
}

/// How long is left before `deadline`.
pub(super) fn remaining_until(deadline: Option<u128>, now_unix_nanos: u128) -> Duration {
    let left = deadline.unwrap_or(0).saturating_sub(now_unix_nanos);
    Duration::from_nanos(left.min(u128::from(u64::MAX)) as u64)
}

fn now_unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
}

/// The time of the last `candidate_applied` record in one history generation's tail. A generation that does not exist
/// holds none; one that cannot be read, or holds a damaged complete line, refuses: it may name the latest application.
fn last_application(history: &Path) -> anyhow::Result<Option<u128>> {
    let Some(mut file) = existing(fs::File::open(history), history)? else {
        return Ok(None);
    };
    let length = file.metadata()?.len();
    let start = length.saturating_sub(HISTORY_TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    // The first line of a tail starts anywhere, and the last may still be being written.
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    lines.pop();
    let mut latest = None;
    for line in lines.iter().skip(usize::from(start > 0)) {
        let record: Value = serde_json::from_slice(line)
            .with_context(|| format!("damaged record in {}", history.display()))?;
        if record["decision"]["decision"] == "candidate_applied" {
            let at = nanos(&record["unix_nanos"])
                .with_context(|| format!("untimed application in {}", history.display()))?;
            latest = latest.max(Some(at));
        }
    }
    Ok(latest)
}

fn existing<T>(opened: std::io::Result<T>, path: &Path) -> anyhow::Result<Option<T>> {
    match opened {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("cannot read {}", path.display())),
    }
}

fn nanos(value: &Value) -> Option<u128> {
    value
        .as_u64()
        .map(u128::from)
        .or_else(|| value.as_str()?.parse().ok())
}

/// The latest `cooldown_until_unix_nanos` anywhere in a document the controller keeps.
fn recorded_cooldown(value: &Value) -> Option<u128> {
    match value {
        Value::Object(map) => map
            .iter()
            .filter_map(|(key, value)| {
                if key == "cooldown_until_unix_nanos" || key == "cooldown_expires_unix_nanos" {
                    nanos(value)
                } else {
                    recorded_cooldown(value)
                }
            })
            .max(),
        Value::Array(values) => values.iter().filter_map(recorded_cooldown).max(),
        _ => None,
    }
}

/// The latest instant any cooldown the controller holds runs until: the last application in either history generation,
/// the controller's own recorded cooldown and every candidate memory entry.
pub(super) fn cooldown_deadline(history: &Path) -> anyhow::Result<Option<u128>> {
    let mut previous = history.as_os_str().to_owned();
    previous.push(".1");
    let applied = last_application(history)?.max(last_application(Path::new(&previous))?);
    let mut deadline =
        applied.map(|at| at.saturating_add(u128::from(ACTION_COOLDOWN_SECONDS) * 1_000_000_000));
    for name in ["daemon_state.json", "candidate-memory.json"] {
        let path = history.with_file_name(name);
        if let Some(bytes) = existing(fs::read(&path), &path)? {
            let document: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("damaged {}", path.display()))?;
            deadline = deadline.max(recorded_cooldown(&document));
        }
    }
    Ok(deadline)
}

/// Whether the validation session still has room for a case after a wait (Audit 37 section 2): what is left of it
/// must cover the case's own bound plus its settling margin.
pub(super) fn session_time_left(
    elapsed: Duration,
    session_seconds: u64,
    case_seconds: u64,
) -> anyhow::Result<()> {
    let left = session_seconds.saturating_sub(elapsed.as_secs());
    anyhow::ensure!(
        left >= case_seconds.saturating_add(CASE_MARGIN_SECONDS),
        "the validation session has {left} s left, less than the next case needs ({case_seconds} s plus {CASE_MARGIN_SECONDS} s): refusing to start it"
    );
    Ok(())
}

/// Settling and watching time a case needs beyond its own resolve bound.
const CASE_MARGIN_SECONDS: u64 = 120;

/// Waits only as long as the controller's own cooldowns still require, and only when the session then still has room
/// for the case that follows.
pub(super) fn wait_out_cooldown(
    history: &Path,
    started: Instant,
    case_seconds: u64,
) -> anyhow::Result<Duration> {
    let remaining = remaining_until(cooldown_deadline(history)?, now_unix_nanos());
    session_time_left(
        started.elapsed().saturating_add(remaining),
        super::SESSION_SECONDS,
        case_seconds,
    )?;
    if !remaining.is_zero() {
        std::thread::sleep(remaining + Duration::from_secs(3));
    }
    Ok(remaining)
}

fn process_ticks(pid: u32) -> anyhow::Result<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat"))?;
    // The command name may contain spaces; the numeric fields start after its closing parenthesis.
    let rest = stat.rsplit_once(')').context("malformed stat")?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Ok(fields[11].parse::<u64>()? + fields[12].parse::<u64>()?)
}

fn rss_kb(pid: u32) -> u64 {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmRSS:"))
                .and_then(|value| value.split_whitespace().next()?.parse().ok())
        })
        .unwrap_or(0)
}

fn main_pid(unit: &str) -> anyhow::Result<u32> {
    Ok(
        run_text("systemctl", &["show", "-p", "MainPID", "--value", unit])?
            .trim()
            .parse()?,
    )
}

/// Temporaries of the candidate memory whose process no longer exists.
pub(super) fn stale_temporaries(state_dir: &Path) -> usize {
    fs::read_dir(state_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            entry
                .file_name()
                .to_str()?
                .strip_prefix("candidate-memory.tmp-")?
                .parse::<u32>()
                .ok()
        })
        .filter(|pid| !Path::new(&format!("/proc/{pid}")).exists())
        .count()
}

/// Idle behaviour: bounded CPU and memory, no state change, and a clean state directory.
pub(super) fn idle(controller: &str, history: &Path, window_seconds: u64) -> Vec<Check> {
    let mut checks = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        let pid = main_pid(controller)?;
        let ticks_per_second: u64 = run_text("getconf", &["CLK_TCK"])?.trim().parse()?;
        let mut offset = Cursor::at_end(history);
        let before = process_ticks(pid)?;
        let started = Instant::now();
        std::thread::sleep(Duration::from_secs(window_seconds));
        let seconds = started.elapsed().as_secs_f64();
        let used = cpu_percent(process_ticks(pid)? - before, ticks_per_second, seconds);
        let records = new_records(history, &mut offset);
        let changes = records
            .iter()
            .filter(|record| {
                is_state_changing(record["decision"]["decision"].as_str().unwrap_or(""))
            })
            .count();
        let rss = rss_kb(pid);
        checks.push(Check::new(
            "idle_controller_cpu_is_bounded",
            used <= IDLE_CPU_PERCENT_LIMIT,
            format!("{used:.2}% of one core over {seconds:.0}s (limit {IDLE_CPU_PERCENT_LIMIT}%)"),
        ));
        checks.push(Check::new(
            "idle_controller_memory_is_bounded",
            rss <= IDLE_RSS_KB_LIMIT,
            format!("{rss} kB resident (limit {IDLE_RSS_KB_LIMIT} kB)"),
        ));
        checks.push(Check::new(
            "an_idle_controller_changes_nothing",
            changes == 0,
            format!(
                "{changes} state-changing decisions among {} records (policy activity such as cooldown is not counted)",
                records.len()
            ),
        ));
        Ok(())
    })();
    if let Err(error) = result {
        checks.push(Check::new(
            "idle_window_measured",
            false,
            format!("{error:#}"),
        ));
    }
    let state_dir = history.parent().map(Path::to_path_buf).unwrap_or_default();
    let stale = stale_temporaries(&state_dir);
    checks.push(Check::new(
        "no_stale_temporary_files_in_the_state_directory",
        stale == 0,
        format!(
            "{stale} candidate-memory temporaries from dead processes in {}",
            state_dir.display()
        ),
    ));
    let bytes = fs::metadata(history).map_or(0, |metadata| metadata.len());
    checks.push(Check::new(
        "history_stays_bounded",
        bytes <= HISTORY_BYTES_LIMIT,
        format!(
            "{bytes} bytes in {} (limit {HISTORY_BYTES_LIMIT})",
            history.display()
        ),
    ));
    checks
}

/// A fixture the controller has applied a mutation to, with the placement before and during.
struct Applied {
    fixture: super::Fixture,
    pid: u32,
    original: Vec<super::evidence::TaskPlacement>,
    /// The workload's placement was read back as different from the original while applied.
    physically_changed: bool,
    offset: Cursor,
    ticks: u64,
    /// The controller already recorded a keep or revert for this application (seen while waiting for it, or since).
    resolved: bool,
}

/// Starts a fixture, waits until the controller applied a mutation, and reads the placement back.
/// The cooldown from an earlier application has already been waited out by the caller.
fn spawn_until_applied(
    out: &Path,
    name: &str,
    history: &Path,
    seconds: u64,
) -> anyhow::Result<Applied> {
    let mut offset = Cursor::at_end(history);
    let fixture = spawn_fixture(out, name, 2, seconds + 60)?;
    let pid = fixture.child.id();
    let ticks = super::isolation::fixture_start_ticks(pid);
    let original = allowed_lists(pid);
    let mut outcome = Outcome::default();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    // The product can revert an experiment about a second after applying it, so the kernel's view is sampled every 50 ms from the
    // start, not once after the record is seen: a change that came and went inside one poll interval is still a change.
    let mut saw_change = false;
    while Instant::now() < deadline && !outcome.applied {
        fold_outcome(&mut outcome, &new_records(history, &mut offset), pid, ticks);
        saw_change |= placement_changed(&original, &allowed_lists(pid));
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::ensure!(
        outcome.applied,
        "the controller never applied a mutation to the fixture"
    );
    // The kernel's own view of the placement, not the controller's report of what it did.
    let mut last = allowed_lists(pid);
    let mut physically_changed = saw_change || placement_changed(&original, &last);
    let readback = Instant::now() + Duration::from_secs(10);
    while !physically_changed && Instant::now() < readback {
        std::thread::sleep(Duration::from_millis(250));
        last = allowed_lists(pid);
        physically_changed = placement_changed(&original, &last);
    }
    if !physically_changed {
        // What the kernel showed is the evidence for the failed check; keep it in the run output.
        eprintln!(
            "placement never differed from the original: original {original:?}, last read {last:?}"
        );
    }
    Ok(Applied {
        fixture,
        pid,
        original,
        physically_changed,
        offset,
        ticks,
        resolved: outcome.resolution.is_some(),
    })
}

/// Whether, at this very moment, the transaction is shown outstanding: the controller has recorded no keep or revert since
/// it applied, and one unrestored root token of this boot records every task the kernel shows on another CPU list. A
/// mutation that was observed earlier but has already reverted does not make a crash case a crash recovery.
fn judge(user: &str, history: &Path, applied: &mut Applied) -> Judgement {
    match resolved_now(history, applied) {
        Some(true) => return Judgement::Resolved,
        Some(false) => {}
        None => return Judgement::NotShown("the controller's history cannot be read".into()),
    }
    let moved = moved_tasks(&applied.original, &allowed_lists(applied.pid));
    let target = Target {
        pid: applied.pid,
        started: applied.ticks,
        moved: &moved,
    };
    let state = format!("/var/lib/stutter/worker-{user}");
    let bound = (|| {
        ledger_binds(
            &root_text(&format!("{state}/issued-tokens.json"))?,
            std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?.trim(),
            Path::new(&state),
            &target,
            &|path| root_text(&path.to_string_lossy()),
        )
    })();
    match bound {
        Ok(true) => Judgement::Outstanding,
        Ok(false) => Judgement::NotShown(format!(
            "no one outstanding token records the {} moved tasks",
            moved.len()
        )),
        Err(error) => Judgement::NotShown(format!("the token evidence cannot be read: {error:#}")),
    }
}

/// Whether the controller has recorded a keep or revert since it applied; `None` when the history cannot say.
fn resolved_now(history: &Path, applied: &mut Applied) -> Option<bool> {
    let mut outcome = Outcome {
        applied: true,
        resolution: None,
    };
    std::fs::File::open(history).ok()?;
    fold_outcome(
        &mut outcome,
        &new_records(history, &mut applied.offset),
        applied.pid,
        applied.ticks,
    );
    // A resolution consumed earlier (by the wait for the application, or by a previous call) is never forgotten.
    applied.resolved |= outcome.resolution.is_some();
    // A damaged or rotated history may have held the resolution: only a complete one shows there was none.
    (applied.resolved || super::evidence::is_complete()).then_some(applied.resolved)
}

/// The controller process behind the unit, by id and start time; `None` when it has none.
fn controller_instance(unit: &str) -> Option<(u32, u64)> {
    let pid = main_pid(unit).ok().filter(|pid| *pid != 0)?;
    Some((pid, super::isolation::fixture_start_ticks(pid)))
}

/// The records written no later than `cutoff`. Only a record the controller could have made before the kill signal was
/// delivered may show that the transaction was already over; what a restarted controller writes comes after it.
pub(super) fn records_up_to(records: &[Value], cutoff: u128) -> Vec<Value> {
    records
        .iter()
        .filter(|record| nanos(&record["unix_nanos"]).is_none_or(|at| at <= cutoff))
        .cloned()
        .collect()
}

/// Whether the controller recorded a keep or revert for the fixture no later than `cutoff`. A record that cannot be timed
/// counts as early: the case is then not shown to be a crash recovery.
fn resolved_by(history: &Path, applied: &mut Applied, cutoff: u128) -> bool {
    let mut outcome = Outcome {
        applied: true,
        resolution: None,
    };
    let records = records_up_to(&new_records(history, &mut applied.offset), cutoff);
    fold_outcome(&mut outcome, &records, applied.pid, applied.ticks);
    applied.resolved |= outcome.resolution.is_some();
    applied.resolved
}
/// A workload that exits while its mutation is applied must leave nothing outstanding and nothing
/// started on its dead process id.
pub(super) fn exit_while_applied(
    out: &Path,
    user: &str,
    history: &Path,
    seconds: u64,
) -> Vec<Check> {
    let case = out.join("exit-while-applied");
    let result = (|| -> anyhow::Result<(bool, bool, usize, bool)> {
        let mut applied =
            spawn_until_applied(&case, "StutterAcceptanceGameExit", history, seconds)?;
        // Judged immediately before the interruption: only a transaction still outstanding makes this a recovery case.
        let interrupted_outstanding = judge(user, history, &mut applied) == Judgement::Outstanding;
        let (pid, mut offset, changed) = (applied.pid, applied.offset, applied.physically_changed);
        drop(applied.fixture);
        let settled = wait_for("the ledger to settle after the exit", 90, || {
            ledger(user).is_ok_and(|(outstanding, _)| outstanding == 0)
        })
        .is_ok();
        // A little longer, watching for any action begun on the dead process id.
        let watch = Instant::now() + Duration::from_secs(10);
        let mut started_on_dead = 0;
        while Instant::now() < watch {
            started_on_dead += new_records(history, &mut offset)
                .iter()
                .filter(|record| record["target"]["root_pid"] == pid)
                .filter(|record| record["decision"]["decision"] == "candidate_applied")
                .count();
            std::thread::sleep(Duration::from_millis(500));
        }
        Ok((changed, settled, started_on_dead, interrupted_outstanding))
    })();
    match result {
        Ok((changed, settled, started, interrupted)) => vec![
            Check::new(
                "exit_interrupted_an_outstanding_applied_transaction",
                interrupted,
                "immediately before the exit the ledger held a token, the kernel showed an original task moved, and no keep or revert was recorded",
            ),
            Check::new(
                "exit_while_applied_had_a_physical_mutation",
                changed,
                "the workload's placement was read back as changed before it exited",
            ),
            Check::new(
                "exit_while_applied_settles_the_token",
                settled,
                "the root ledger had nothing outstanding after the workload exited",
            ),
            Check::new(
                "no_action_is_started_on_an_exited_workload",
                started == 0,
                format!("{started} actions started on the exited process id"),
            ),
        ],
        Err(error) => vec![Check::new(
            "exit_while_applied",
            false,
            format!("{error:#}"),
        )],
    }
}

/// What the kill case observed.
struct KillOutcome {
    interrupted: bool,
    changed: bool,
    restarted: bool,
    settled: bool,
    restored: bool,
    original: Vec<super::evidence::TaskPlacement>,
    after: Vec<super::evidence::TaskPlacement>,
}

/// The controller dying while a mutation is applied must be recovered after its restart: it runs as a
/// new process, the root ledger settles and the workload's original placement returns.
pub(super) fn controller_killed_while_applied(
    out: &Path,
    user: &str,
    controller: &str,
    history: &Path,
    seconds: u64,
) -> Vec<Check> {
    let case = out.join("controller-killed-while-applied");
    let result = (|| -> anyhow::Result<KillOutcome> {
        let mut applied =
            spawn_until_applied(&case, "StutterAcceptanceGameKill", history, seconds)?;
        let instance = controller_instance(controller)
            .context("the controller has no main process to interrupt")?;
        let old_pid = instance.0;
        // Judged immediately before the kill. A refusal leaves the service running; dropping the fixture as this returns
        // ends the transaction through the product's own exit handling.
        let judged = judge(user, history, &mut applied);
        if let Err(refusal) = interrupt_if_shown(
            &judged,
            || controller_instance(controller) == Some(instance),
            || resolved_now(history, &mut applied),
            || {
                run_text(
                    "sudo",
                    &["-n", "systemctl", "kill", "--signal=SIGKILL", controller],
                )
                .map(drop)
            },
        )? {
            anyhow::bail!("the controller was not killed: {refusal}");
        }
        // A keep or revert written up to the moment the signal had been delivered may have ended the transaction before it
        // landed; one written after it is the restarted controller's recovery. Nothing is recorded that early, or the case
        // is not shown to have interrupted anything.
        let interrupted = !resolved_by(history, &mut applied, now_unix_nanos());
        // A new process, not an `active` state observed before the old one was reaped.
        let restarted = wait_for("the controller to restart as a new process", 90, || {
            is_active(controller)
                && main_pid(controller).is_ok_and(|pid| pid != 0 && pid != old_pid)
        })
        .is_ok()
            && !Path::new(&format!("/proc/{old_pid}")).exists();
        let settled = wait_for("the ledger to settle after the kill", 120, || {
            ledger(user).is_ok_and(|(outstanding, _)| outstanding == 0)
        })
        .is_ok();
        let after = allowed_lists(applied.pid);
        Ok(KillOutcome {
            interrupted,
            changed: applied.physically_changed,
            restarted,
            settled,
            restored: placement_restored(&applied.original, &after),
            original: applied.original,
            after,
        })
    })();
    match result {
        Ok(KillOutcome {
            interrupted,
            changed,
            restarted,
            settled,
            restored,
            original,
            after,
        }) => vec![
            Check::new(
                "controller_kill_interrupted_an_outstanding_applied_transaction",
                interrupted,
                "immediately before the kill the ledger held a token, the kernel showed an original task moved, and no keep or revert was recorded",
            ),
            Check::new(
                "controller_killed_while_applied_had_a_physical_mutation",
                changed,
                "the workload's placement was read back as changed before the kill",
            ),
            Check::new(
                "controller_restarts_as_a_new_process_after_a_kill",
                restarted,
                "a different main pid, the old pid reaped, the unit active",
            ),
            Check::new(
                "controller_killed_while_applied_settles_the_token",
                settled,
                "the root ledger had nothing outstanding",
            ),
            Check::new(
                "controller_killed_while_applied_restores_the_placement",
                restored,
                format!(
                    "{after:?} against {original:?}; tasks started since, judged neither way: {:?}",
                    new_tasks(&original, &after)
                ),
            ),
        ],
        Err(error) => vec![Check::new(
            "controller_killed_while_applied",
            false,
            format!("{error:#}"),
        )],
    }
}

/// The lifecycle an administrator relies on, run while the action cooldown elapses.
pub(super) fn lifecycle(user: &str, controller: &str, worker: &str) -> Check {
    let result = (|| -> anyhow::Result<()> {
        run_text("sudo", &["-n", "systemctl", "restart", controller])?;
        wait_for("the controller to restart", 30, || is_active(controller))?;
        run_text("sudo", &["-n", "systemctl", "stop", worker])?;
        wait_for("both units to stop", 30, || {
            is_inactive(worker) && is_inactive(controller)
        })?;
        anyhow::ensure!(
            ledger(user)?.0 == 0,
            "stopping the worker left a token outstanding"
        );
        run_text("sudo", &["-n", "systemctl", "start", worker])?;
        wait_for("both units to start again", 60, || {
            is_active(worker) && is_active(controller)
        })?;
        Ok(())
    })();
    Check::new(
        "restart_stop_and_start_leave_a_clean_service",
        result.is_ok(),
        match &result {
            Ok(()) => {
                "controller restart, worker stop (controller followed), worker start".to_owned()
            }
            Err(error) => format!("{error:#}"),
        },
    )
}

pub(super) fn history_path(user: &str) -> PathBuf {
    PathBuf::from(format!(
        "/var/lib/stutter/autotune-{user}/.local/state/stutter/autotune/history.jsonl"
    ))
}
