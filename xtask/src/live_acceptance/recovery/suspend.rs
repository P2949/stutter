//! Real system suspend/resume acceptance. It suspends the machine, so it only
//! runs with an explicit operator opt-in and is never part of the recovery suite.
use super::{case::start_workload, *};
use crate::live_acceptance::evidence::LiveAcceptanceSuite;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SuspendOptions {
    pub allow_system_suspend: bool,
    pub suspend_command: String,
    pub rtcwake_seconds: Option<u64>,
    pub resume_timeout_seconds: u64,
}

fn blocked(message: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("BLOCKED: {message}")
}
fn suspend_successes() -> Option<u64> {
    fs::read_to_string("/sys/power/suspend_stats/success")
        .ok()?
        .trim()
        .parse()
        .ok()
}
fn refused_authorization(stderr: &str) -> bool {
    [
        "Interactive authentication required",
        "Access denied",
        "Permission denied",
        "Operation not permitted",
        "not authorized",
    ]
    .iter()
    .any(|refusal| stderr.contains(refusal))
}
/// Whether a refused suspend request may be repeated through non-interactive sudo. Only a request the system itself refused
/// is repeated: if the kernel counted a suspend, or the counter can no longer be read, or the failure was anything but a
/// refusal of authorisation, the request may already have taken effect and is never sent twice.
fn may_repeat_with_sudo(counter_now: Option<u64>, counter_before: u64, stderr: &str) -> bool {
    counter_now == Some(counter_before) && refused_authorization(stderr)
}

/// Runs one command: program, arguments and the label its output is stored under.
type Runner<'a> = dyn FnMut(&str, &[String], &str) -> anyhow::Result<()> + 'a;

/// Sends one suspend request through `run`. A suite that runs outside the user's login session (a delegated cgroup
/// subtree) is refused interactive authorisation; non-interactive sudo is the same fallback the RTC alarm uses, never a
/// password prompt. Only a refused request is repeated: one that timed out, or after which the kernel counted a suspend,
/// may already have taken effect.
fn request_suspend(
    program: &str,
    words: &[String],
    suspends_before: u64,
    counter: &dyn Fn() -> Option<u64>,
    run: &mut Runner<'_>,
    refusal: &dyn Fn() -> String,
) -> anyhow::Result<()> {
    run(program, words, "suspend")
        .or_else(|first| {
            if !may_repeat_with_sudo(counter(), suspends_before, &refusal()) {
                return Err(first);
            }
            let mut sudo = vec!["-n".to_owned(), program.to_owned()];
            sudo.extend_from_slice(words);
            run("sudo", &sudo, "suspend-sudo")
        })
        .map_err(|error| command_failure(acceptance(Some(suspends_before), counter()), &error))
}

/// What the kernel's own counter says about a suspend request, whatever the command reported.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Acceptance {
    /// A counter could not be read: acceptance can be neither shown nor excluded.
    Unknown,
    /// The counter did not move: the system did not suspend.
    NotCounted,
    /// The counter rose: the system suspended, whatever the command said.
    Counted,
}

fn acceptance(before: Option<u64>, after: Option<u64>) -> Acceptance {
    match (before, after) {
        (Some(before), Some(after)) if after > before => Acceptance::Counted,
        (Some(_), Some(_)) => Acceptance::NotCounted,
        _ => Acceptance::Unknown,
    }
}

/// A failed suspend command after which the kernel counted a suspend is a failed suspend/resume, not a blocked run;
/// only a suspend that did not happen, or cannot be shown either way, is blocked.
fn command_failure(acceptance: Acceptance, error: &anyhow::Error) -> anyhow::Error {
    let message = format!("suspend command failed or never resumed ({acceptance:?}): {error:#}");
    match acceptance {
        Acceptance::Counted => anyhow::anyhow!("{message}"),
        Acceptance::NotCounted | Acceptance::Unknown => blocked(message),
    }
}

/// The kernel's count after the resume, which must be readable and higher: a command that returned and a controller
/// that reacted do not show that the machine slept.
fn counted_after(before: u64, after: Option<u64>) -> anyhow::Result<u64> {
    let after = after.context("suspend_stats is unreadable after resume")?;
    ensure!(
        after > before,
        "kernel suspend_stats did not record a successful suspend"
    );
    Ok(after)
}

/// What a failed suspend request left behind: the controller is given `wait` to end, and the state is read back.
fn after_failed_request(
    controller: &mut OwnedChild,
    wait: Duration,
    restored: impl FnOnce() -> anyhow::Result<bool>,
) -> String {
    let deadline = Instant::now() + wait;
    while matches!(controller.0.try_wait(), Ok(None)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    // A controller still running is killed when this returns: what it had not restored stays so, and the
    // record has to say that it did not end by itself.
    let forced = if matches!(controller.0.try_wait(), Ok(None)) {
        "; the controller was still running and was killed"
    } else {
        ""
    };
    match restored() {
        Ok(true) => format!("the suspend case failed; the original state was read back{forced}"),
        Ok(false) => {
            format!("the suspend case failed and the original state was NOT restored{forced}")
        }
        Err(error) => format!(
            "the suspend case failed and the state could not be read back: {error:#}{forced}"
        ),
    }
}

/// How often the kernel says a suspend failed, when it says.
fn suspend_failures() -> Option<u64> {
    fs::read_to_string("/sys/power/suspend_stats/fail")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Cleans up whatever the case did, then reports the case. A case that passed but left an owned task running is not a
/// pass.
fn after_cleanup(
    result: anyhow::Result<Value>,
    cleanup: impl FnOnce() -> anyhow::Result<bool>,
) -> anyhow::Result<Value> {
    let clean = cleanup()?;
    let mut result = result?;
    ensure!(clean, "owned helper cleanup/reaping failed");
    result["cleanup_verified"] = json!(true);
    Ok(result)
}

fn unix_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis())
}

pub(super) fn run(
    root: &Path,
    out: &Path,
    binary: &Path,
    mutation: AcceptanceMutation,
    options: &SuspendOptions,
) -> anyhow::Result<()> {
    if mutation == AcceptanceMutation::Nice {
        stutter::api::autotune::prepare_nice_validation_process()?;
    }
    ensure!(
        cfg!(target_os = "linux"),
        "suspend acceptance requires Linux"
    );
    fs::create_dir(out).context("suspend evidence directory must be new")?;
    let out = fs::canonicalize(out)?;
    fs::write(
        out.join("acceptance.toml"),
        "# Isolated suspend/resume acceptance\n",
    )?;
    let mut cases = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        if !options.allow_system_suspend {
            return Err(blocked(
                "this suite suspends the machine; pass --allow-system-suspend to opt in",
            ));
        }
        // Without the kernel's own counter a resume cannot be attributed to a real suspend,
        // so the machine is not suspended at all.
        if suspend_successes().is_none() {
            return Err(blocked("/sys/power/suspend_stats/success is unreadable"));
        }
        // A tree or binary that may not be tested is a precondition not met, not a failed suspend.
        evidence::metadata(
            root,
            &out,
            &root.join(binary),
            LiveAcceptanceSuite::SuspendResume,
        )
        .map_err(|error| blocked(format!("{error:#}")))?;
        let target = super::target_for(mutation)?;
        cases.push(case(&std::env::current_exe()?, &out, target, options)?);
        Ok(())
    })();
    let blocked_error = result
        .as_ref()
        .err()
        .is_some_and(|error| format!("{error:#}").contains("BLOCKED:"));
    let status = match (&result, blocked_error) {
        (Ok(()), _) => "PASS",
        (Err(_), true) => "BLOCKED",
        (Err(_), false) => "FAIL",
    };
    evidence::write_result(
        &out,
        LiveAcceptanceSuite::SuspendResume,
        json!({"schema_version":1,"evidence_kind":"controlled_real","status":status,"cases":cases,
        "error":result.as_ref().err().map(|error|format!("{error:#}")),
        "mutation":mutation.as_str(),
        "scope":format!("one real system suspend/resume with an active {} candidate; production lifecycle policy in AutotuneRuntime", mutation.as_str()),
        "not_claimed":["suspend during apply/verify/rollback","multiple suspend cycles","planner/measurement behavior after stabilization","portable verified bundle"],
        "privacy":"local raw evidence; canonical sanitization/export remains separate"}),
    )?;
    println!("{status}: suspend/resume evidence {}", out.display());
    result
}

fn case(
    executable: &Path,
    out: &Path,
    target: AcceptanceTarget,
    options: &SuspendOptions,
) -> anyhow::Result<Value> {
    let mutation = target.mutation;
    // The workload duration is monotonic (excludes time asleep), so the maximum bound
    // covers the awake time around one suspend.
    let mut workload = start_workload(executable, out, 90)?;
    let root = workload.0.id();
    let root_ticks = start_ticks(root)?;
    case::prepare_fixture(out, root, mutation)?;
    let before = procfs::snapshot(mutation, root, root_ticks)?;
    let desired = target.value;
    ensure!(
        before
            .values()
            .all(|task| procfs::applied_value(mutation, &task.mask, desired)
                .is_ok_and(|v| v != task.mask)),
        "no effective property change for owned helper"
    );
    let result = (|| -> anyhow::Result<Value> {
        write_json(&out.join("before.json"), &procfs::value(&before))?;
        let mut controller = OwnedChild(
            Command::new(executable)
                .args(["recovery-controller", "suspend-resume", "--out"])
                .arg(out)
                .args([
                    "--tree-pid",
                    &root.to_string(),
                    "--tree-ticks",
                    &root_ticks.to_string(),
                    "--mutation",
                    mutation.as_str(),
                    "--value",
                    &target.value.to_string(),
                    "--owner-pid",
                    &std::process::id().to_string(),
                    "--owner-ticks",
                    &start_ticks(std::process::id())?.to_string(),
                    "--resume-timeout-seconds",
                    &options.resume_timeout_seconds.to_string(),
                ])
                .env("STUTTER_CONFIG", out.join("acceptance.toml"))
                .env("HOME", out)
                .env(ACCEPTANCE_SYSFS_ENV, out.join("fake-sysfs"))
                .stdout(fs::File::create(out.join("controller.stdout"))?)
                .stderr(fs::File::create(out.join("controller.stderr"))?)
                .spawn()?,
        );
        wait_file(&out.join("controller-started.json"), &mut controller, 10)?;
        let ready = wait_file(&out.join("suspend-ready.json"), &mut controller, 20)?;
        ensure!(
            ready["journal_state"] == "measuring"
                && ready["rollback_token_present"] == true
                && ready["active_experiment"] == true
                && ready["window_intervals"] == 1,
            "pre-suspend controller state differs: {ready}"
        );
        let at_ready = procfs::snapshot(mutation, root, root_ticks)?;
        ensure!(
            procfs::changed(mutation, &before, &at_ready, desired)? == 5,
            "candidate is not physically applied before suspend"
        );
        write_json(&out.join("at-suspend.json"), &procfs::value(&at_ready))?;
        let suspends_before =
            suspend_successes().context("suspend_stats became unreadable before suspend")?;
        let failures_before =
            suspend_failures().context("/sys/power/suspend_stats/fail is unreadable")?;
        let pre = json!({"unix_ms":unix_ms().to_string(),"suspend_stats_success":suspends_before,"suspend_stats_fail":failures_before,"controller":ready});
        write_json(&out.join("pre-suspend-receipt.json"), &pre)?;
        if let Some(seconds) = options.rtcwake_seconds {
            let arm = args(&["-m", "no", "-s", &seconds.to_string()]);
            // Writing the RTC alarm needs privilege. An unprivileged campaign user falls back to
            // non-interactive sudo, and never to a password prompt.
            command(
                Path::new("rtcwake"),
                &arm,
                out,
                "rtcwake-arm",
                Duration::from_secs(10),
            )
            .or_else(|_| {
                let mut sudo = args(&["-n", "rtcwake"]);
                sudo.extend(arm.clone());
                command(
                    Path::new("sudo"),
                    &sudo,
                    out,
                    "rtcwake-arm-sudo",
                    Duration::from_secs(10),
                )
            })
            .map_err(|error| blocked(format!("could not arm RTC wake alarm: {error:#}")))?;
        }
        let mut words = options.suspend_command.split_whitespace();
        let program = words.next().context("empty suspend command")?;
        let words = words.map(str::to_owned).collect::<Vec<_>>();
        let timeout = Duration::from_secs(options.resume_timeout_seconds);
        let requested = request_suspend(
            program,
            &words,
            suspends_before,
            &suspend_successes,
            &mut |program, words, label| {
                command(Path::new(program), words, out, label, timeout).map(|_| ())
            },
            &|| fs::read_to_string(out.join("suspend.stderr")).unwrap_or_default(),
        );
        if let Err(error) = requested {
            // The controller rolls back when it sees no suspend: wait for it, then read the state back.
            let wait = options.resume_timeout_seconds.saturating_add(30);
            let state = after_failed_request(&mut controller, Duration::from_secs(wait), || {
                Ok(procfs::snapshot(mutation, root, root_ticks)? == before)
            });
            return Err(error.context(state));
        }
        // The machine has suspended: however resume handling goes from here, what it left behind is read back.
        let resumed = (|| -> anyhow::Result<Value> {
            let handled = wait_file(&out.join("resume-handled.json"), &mut controller, 120)?;
            let status = controller.0.wait()?;
            ensure!(status.success(), "controller exited with {status}");
            let slept_ms: u128 = handled["slept_ms"]
                .as_str()
                .and_then(|value| value.parse().ok())
                .context("slept_ms missing")?;
            ensure!(
                slept_ms >= 5_000,
                "suspended interval too short: {slept_ms}"
            );
            let actions = handled["actions"]
                .as_array()
                .context("actions missing")?
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            for required in [
                "clear_measurement_windows",
                "wait_stabilization",
                "refresh_target_identity",
            ] {
                ensure!(
                    actions.contains(&required),
                    "resume policy lacks {required}"
                );
            }
            ensure!(
                handled["window_intervals"] == 0 && handled["active_experiment"] == false,
                "pre-suspend measurement or candidate survived resume: {handled}"
            );
            ensure!(
                matches!(
                    handled["journal_state"].as_str(),
                    Some("reverted" | "clean")
                ),
                "journal did not reach a terminal state: {handled}"
            );
            ensure!(
                handled["cooldown_remaining_ms"]
                    .as_str()
                    .and_then(|value| value.parse::<u128>().ok())
                    .is_some_and(|ms| ms > 0),
                "no stabilization cooldown after resume"
            );
            let restored = procfs::snapshot(mutation, root, root_ticks)?;
            ensure!(
                restored == before,
                "independent readback differs after resume"
            );
            write_json(&out.join("restored.json"), &procfs::value(&restored))?;
            let suspends_after = counted_after(suspends_before, suspend_successes())?;
            let failures_after =
                suspend_failures().context("suspend_stats/fail became unreadable")?;
            ensure!(
                failures_after == failures_before,
                "the kernel counted a failed suspend: {failures_before} then {failures_after}"
            );
            Ok(
                json!({"status":"PASS","processes":3,"tasks":5,"pre_suspend":pre,"resume":handled,
            "kernel_suspend_stats":{"before":suspends_before,"after":suspends_after,"fail":failures_after},
            "independent_restoration":true}),
            )
        })();
        resumed.map_err(|error| {
            let state = after_failed_request(&mut controller, Duration::from_secs(30), || {
                Ok(procfs::snapshot(mutation, root, root_ticks)? == before)
            });
            error.context(state)
        })
    })();
    after_cleanup(result, || {
        let _ = workload.0.kill();
        let root_reaped = workload.0.wait().is_ok();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !procfs::stopped(&before) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let stopped = procfs::stopped(&before);
        write_json(
            &out.join("cleanup.json"),
            &json!({"root_reaped":root_reaped,"all_owned_task_identities_ceased_running":stopped}),
        )?;
        Ok(stopped && root_reaped)
    })
}

#[cfg(test)]
mod tests {
    use super::{
        Acceptance, acceptance, after_cleanup, command_failure, counted_after,
        may_repeat_with_sudo, request_suspend,
    };

    #[test]
    fn a_failed_suspend_request_waits_for_the_controller_and_reports_what_it_read_back() {
        for (restored, expected) in [
            (Ok(true), "the original state was read back"),
            (Ok(false), "NOT restored"),
            (Err(anyhow::anyhow!("gone")), "could not be read back"),
        ] {
            let mut controller = super::super::super::OwnedChild(
                std::process::Command::new("true").spawn().unwrap(),
            );
            let mut read = false;
            let state = super::after_failed_request(
                &mut controller,
                std::time::Duration::from_secs(30),
                || {
                    read = true;
                    restored
                },
            );
            assert!(read && state.contains(expected), "{state}");
            assert!(controller.0.try_wait().unwrap().is_some());
        }
    }

    #[test]
    fn a_resume_without_a_readable_higher_kernel_count_is_not_a_suspend() {
        assert_eq!(counted_after(7, Some(8)).unwrap(), 8);
        for after in [None, Some(7), Some(6)] {
            assert!(counted_after(7, after).is_err(), "{after:?}");
        }
    }

    #[test]
    fn cleanup_runs_whatever_the_case_did_and_a_dirty_pass_is_not_a_pass() {
        let mut ran = 0;
        let failed = after_cleanup(Err(anyhow::anyhow!("failed resume")), || {
            ran += 1;
            Ok(true)
        });
        assert_eq!(failed.unwrap_err().to_string(), "failed resume");
        let dirty = after_cleanup(Ok(serde_json::json!({})), || {
            ran += 1;
            Ok(false)
        });
        assert!(dirty.unwrap_err().to_string().contains("cleanup"));
        let clean = after_cleanup(Ok(serde_json::json!({})), || Ok(true)).unwrap();
        assert_eq!(clean["cleanup_verified"], true);
        assert_eq!(ran, 2);
    }

    /// One suspend request only: a request is repeated solely when it was refused authorisation and the kernel's own
    /// counter shows no suspend happened (XT-01/XT-02).
    #[test]
    fn a_suspend_request_is_never_repeated_unless_it_was_refused_and_the_counter_is_unchanged() {
        let refusal = "Interactive authentication required.";
        assert!(may_repeat_with_sudo(Some(7), 7, refusal));
        // The kernel counted a suspend: the request took effect, whatever it reported.
        assert!(!may_repeat_with_sudo(Some(8), 7, refusal));
        // The counter cannot be read now (missing stats): nothing can be shown, so nothing is repeated.
        assert!(!may_repeat_with_sudo(None, 7, refusal));
        // Anything but a refusal, such as a timeout or a failed resume, is ambiguous.
        assert!(!may_repeat_with_sudo(Some(7), 7, ""));
        assert!(!may_repeat_with_sudo(
            Some(7),
            7,
            "Failed to resume: timed out"
        ));
    }

    #[test]
    fn the_kernel_counter_decides_acceptance_not_the_command_or_a_missing_reading() {
        // A command that errored after the kernel counted a suspend was still accepted.
        assert_eq!(acceptance(Some(7), Some(8)), Acceptance::Counted);
        assert_eq!(acceptance(Some(7), Some(7)), Acceptance::NotCounted);
        // A counter that went backwards is no acceptance either.
        assert_eq!(acceptance(Some(7), Some(6)), Acceptance::NotCounted);
        // Missing stats before or after prove nothing.
        assert_eq!(acceptance(None, Some(8)), Acceptance::Unknown);
        assert_eq!(acceptance(Some(7), None), Acceptance::Unknown);
        assert_eq!(acceptance(None, None), Acceptance::Unknown);
    }

    #[test]
    fn a_command_error_after_a_counted_suspend_is_a_failure_not_a_blocked_run() {
        let error = anyhow::anyhow!("timed out");
        let label = |acceptance| format!("{:#}", command_failure(acceptance, &error));
        // The run status is BLOCKED exactly when the message says so.
        assert!(
            !label(Acceptance::Counted).starts_with("BLOCKED:"),
            "accepted suspend"
        );
        for unproven in [Acceptance::NotCounted, Acceptance::Unknown] {
            assert!(label(unproven).starts_with("BLOCKED:"), "{unproven:?}");
        }
        assert!(label(Acceptance::Counted).contains("(Counted): timed out"));
    }

    /// Runs the request against a fake system: what each command does, what the kernel counter reads afterwards and what
    /// the refused command printed. Returns the labels sent and the outcome.
    fn request(
        results: &[bool],
        counter_after: Option<u64>,
        stderr: &str,
    ) -> (Vec<String>, Result<(), String>) {
        let mut sent = Vec::new();
        let outcome = request_suspend(
            "systemctl",
            &["suspend".to_owned()],
            7,
            &|| counter_after,
            &mut |program, words, label| {
                sent.push(format!("{label}:{program} {}", words.join(" ")));
                if results[sent.len() - 1] {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("command failed"))
                }
            },
            &|| stderr.to_owned(),
        )
        .map_err(|error| format!("{error:#}"));
        (sent, outcome)
    }

    #[test]
    fn a_fake_suspend_is_sent_once_unless_refused_and_is_labelled_by_what_the_kernel_counted() {
        let refused = "Interactive authentication required.";
        let plain = "suspend:systemctl suspend";
        let sudo = "suspend-sudo:sudo -n systemctl suspend";
        let (sent, outcome) = request(&[true], Some(8), "");
        assert_eq!((sent, outcome), (vec![plain.to_owned()], Ok(())));
        // Accepted, then an error such as a failed resume: one request, and a failure rather than a blocked run.
        let (sent, outcome) = request(&[false], Some(8), refused);
        assert_eq!(sent, [plain]);
        assert!(!outcome.unwrap_err().starts_with("BLOCKED:"));
        // No readable counter: nothing can be shown, so nothing is repeated.
        let (sent, outcome) = request(&[false], None, refused);
        assert_eq!(sent, [plain]);
        assert!(outcome.unwrap_err().starts_with("BLOCKED:"));
        // Refused and not counted: repeated through non-interactive sudo exactly once.
        let (sent, outcome) = request(&[false, true], Some(7), refused);
        assert_eq!(
            (sent, outcome),
            (vec![plain.to_owned(), sudo.to_owned()], Ok(()))
        );
        let (sent, outcome) = request(&[false, false], Some(7), refused);
        assert_eq!(sent, [plain, sudo]);
        assert!(outcome.unwrap_err().starts_with("BLOCKED:"));
        // A failure that is no refusal is never repeated.
        let (sent, outcome) = request(&[false], Some(7), "timed out");
        assert_eq!(sent, [plain]);
        assert!(outcome.unwrap_err().starts_with("BLOCKED:"));
    }
}
