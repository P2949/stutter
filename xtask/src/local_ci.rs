//! The canonical local verification contract.
//!
//! Verification is repository-owned and runs on the workstation: this module is the single place
//! that lists what must pass. Hosted CI, GitHub runners and check-runs play no part in it (see
//! `local_ci_policy` and docs/LOCAL_VERIFICATION.md).
use std::{fs, path::Path, process::Command};

use anyhow::{Context, ensure};

use crate::{
    process::{run_process, run_process_capture_stdout, rustup_toolchain},
    release_output::{Destination, Staging},
    validation_campaign::release::package::{RELEASE_BUILD, built_ebpf_object},
    workflow::CommandSpec,
};

const fn spec(program: &'static str, args: &'static [&'static str]) -> CommandSpec {
    CommandSpec { program, args }
}

/// One named, independently rerunnable stage of the full CI.
#[derive(Clone, Copy, Debug)]
pub struct Stage {
    pub name: &'static str,
    pub commands: &'static [CommandSpec],
}

const POLICY: &[CommandSpec] = &[spec(
    "cargo",
    &["run", "-q", "-p", "xtask", "--", "local-ci-policy"],
)];

const LINT: &[CommandSpec] = &[
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "no-allow-attrs"],
    ),
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "dependency-hygiene"],
    ),
];

/// fmt, build, clippy and the full workspace tests (`scripts/smoke/build.sh`), plus the members
/// that are not default workspace members.
const BUILD: &[CommandSpec] = &[
    spec("bash", &["scripts/smoke/build.sh"]),
    spec(
        "cargo",
        &[
            "clippy",
            "-p",
            "xtask",
            "-p",
            "stutter-validation-runner",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    ),
    // `--all-targets` skips doctests, among them the `compile_fail` proofs of what callers cannot construct.
    spec("cargo", &["test", "--doc"]),
    spec("cargo", &["test", "-p", "xtask"]),
    // The Wayland probe is compiled out of the default features, so its tests run only with the feature on.
    spec(
        "cargo",
        &[
            "test",
            "-p",
            "stutter",
            "--features",
            "wayland-probe",
            "--lib",
            "wayland_probe",
        ],
    ),
    spec("cargo", &["test", "-p", "stutter-validation-runner"]),
];

const OBJECTIVE: &[CommandSpec] = &[
    spec(
        "cargo",
        &["test", "-p", "stutter", "--lib", "autotune::objective"],
    ),
    spec(
        "cargo",
        &[
            "run",
            "-q",
            "-p",
            "xtask",
            "--",
            "objective-docs",
            "--check",
        ],
    ),
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "capability-check"],
    ),
];

const SMOKE: &[CommandSpec] = &[
    spec("bash", &["scripts/smoke/offline_recommendation.sh"]),
    spec("bash", &["scripts/smoke/advisor_offline.sh"]),
];

const CAMPAIGN: &[CommandSpec] = &[
    spec("cargo", &["test", "-p", "xtask", "validation_campaign"]),
    spec("cargo", &["test", "-p", "stutter-validation-runner"]),
    spec(
        "cargo",
        &["test", "-p", "xtask", "validation_campaign::tests::kernels"],
    ),
    spec(
        "cargo",
        &[
            "test",
            "-p",
            "xtask",
            "--",
            "validation_campaign::tests::scenarios",
            "validation_campaign::tests::capture_exec",
            "validation_campaign::tests::corpus",
            "validation_campaign::tests::frame_score",
            "validation_campaign::tests::overhead_real",
            "validation_campaign::tests::workloads",
        ],
    ),
    spec(
        "cargo",
        &[
            "test",
            "-p",
            "xtask",
            "--",
            "validation_campaign::tests::landing",
            "validation_campaign::tests::integration",
            "validation_campaign::tests::policy",
            "validation_campaign::tests::policy_tasks",
            "validation_campaign::tests::release",
        ],
    ),
    spec(
        "cargo",
        &[
            "test",
            "-p",
            "xtask",
            "--",
            "diagnosis_calibration",
            "capability_check",
        ],
    ),
];

const DAEMON_SAFETY: &[CommandSpec] = &[
    spec("bash", &["scripts/check-autotune-safety.sh"]),
    spec(
        "cargo",
        &["test", "-p", "stutter", "--lib", "startup_recovery"],
    ),
    spec("cargo", &["test", "-p", "stutter", "--lib", "prepared"]),
    spec(
        "cargo",
        &["test", "-p", "stutter", "--lib", "fault_reporting"],
    ),
    spec("cargo", &["test", "-p", "stutter", "autotune::simulation"]),
    spec(
        "cargo",
        &["test", "-p", "stutter", "actions::runner::tests"],
    ),
    spec("cargo", &["test", "-p", "stutter", "daemon::policy::tests"]),
    spec("cargo", &["test", "-p", "stutter", "watchdog"]),
    spec("cargo", &["test", "-p", "stutter", "soak"]),
    spec("cargo", &["test", "-p", "stutter", "service"]),
    spec("cargo", &["test", "-p", "stutter", "release"]),
    spec("cargo", &["test", "-p", "stutter", "acceptance"]),
    spec("cargo", &["test", "-p", "stutter", "architecture_tests"]),
];

const SCHEMA: &[CommandSpec] = &[
    spec(
        "cargo",
        &["test", "-p", "stutter", "artifact_contract_tests"],
    ),
    spec("cargo", &["test", "-p", "stutter", "validation_corpus"]),
];

pub const CI_STAGES: &[Stage] = &[
    Stage {
        name: "policy",
        commands: POLICY,
    },
    Stage {
        name: "lint",
        commands: LINT,
    },
    Stage {
        name: "build",
        commands: BUILD,
    },
    Stage {
        name: "objective",
        commands: OBJECTIVE,
    },
    Stage {
        name: "smoke",
        commands: SMOKE,
    },
    Stage {
        name: "campaign",
        commands: CAMPAIGN,
    },
    Stage {
        name: "daemon-safety",
        commands: DAEMON_SAFETY,
    },
    Stage {
        name: "schema",
        commands: SCHEMA,
    },
];

/// The cheap admission gate: nothing here builds the workspace.
const FAST: &[CommandSpec] = &[
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "local-ci-policy"],
    ),
    spec("cargo", &["fmt", "--all", "--", "--check"]),
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "no-allow-attrs"],
    ),
    spec(
        "cargo",
        &[
            "run",
            "-q",
            "-p",
            "xtask",
            "--",
            "objective-docs",
            "--check",
        ],
    ),
    spec(
        "cargo",
        &["run", "-q", "-p", "xtask", "--", "capability-check"],
    ),
    spec("git", &["diff", "--check"]),
];

pub fn verify_fast(root: &Path) -> anyhow::Result<()> {
    for command in FAST {
        run_process(root, command.program, command.args)?;
    }
    println!("verify-fast: PASS");
    Ok(())
}

pub fn list_stages() {
    for stage in CI_STAGES {
        println!("{}", stage.name);
    }
}

/// The full deterministic, non-root CI; `only` reruns one named stage.
pub fn ci(root: &Path, only: Option<&str>) -> anyhow::Result<()> {
    let stages: Vec<&Stage> = match only {
        Some(name) => {
            let stage = CI_STAGES.iter().find(|stage| stage.name == name);
            vec![stage.with_context(|| {
                format!(
                    "no CI stage `{name}`; stages: {}",
                    CI_STAGES
                        .iter()
                        .map(|s| s.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?]
        }
        None => CI_STAGES.iter().collect(),
    };
    let timeout = std::env::var("STUTTER_XTASK_CI_TIMEOUT_SECS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()
        .context("STUTTER_XTASK_CI_TIMEOUT_SECS must be a positive integer")?
        .unwrap_or(6 * 60 * 60);
    ensure!(timeout > 0, "CI timeout must be positive");
    run_stages(root, &stages, std::time::Duration::from_secs(timeout))?;
    println!("ci: PASS");
    Ok(())
}

/// A test command that filters by name. A renamed or removed test would leave its gate passing.
fn names_tests(command: &CommandSpec) -> bool {
    let mut args = command.args.iter();
    if command.program != "cargo" || args.next() != Some(&"test") {
        return false;
    }
    while let Some(arg) = args.next() {
        if *arg == "-p" {
            args.next();
        } else if *arg != "--" && !arg.starts_with('-') {
            return true;
        }
    }
    false
}

/// The tests that passed, over every test binary of one `cargo test` output.
fn tests_passed(output: &str) -> usize {
    output
        .lines()
        .filter_map(|line| line.strip_prefix("test result: ok. "))
        .filter_map(|rest| rest.split_once(" passed")?.0.parse::<usize>().ok())
        .sum()
}

fn run_stages(root: &Path, stages: &[&Stage], timeout: std::time::Duration) -> anyhow::Result<()> {
    let deadline = std::time::Instant::now()
        .checked_add(timeout)
        .context("CI timeout exceeds the monotonic clock range")?;
    for stage in stages {
        println!("=== ci stage: {} ===", stage.name);
        for command in stage.commands {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            ensure!(
                !remaining.is_zero(),
                "whole-CI deadline exceeded before {}",
                stage.name
            );
            let mut policy = crate::process::stage_policy();
            policy.timeout = Some(
                policy
                    .timeout
                    .map_or(remaining, |limit| limit.min(remaining)),
            );
            let output = crate::process::run_process_output(
                root,
                command.program,
                command.args,
                &[],
                &policy,
            )
            .with_context(|| format!("CI stage {} (whole-CI deadline enforced)", stage.name))?;
            ensure!(
                !names_tests(command) || tests_passed(&output) > 0,
                "CI stage {}: `{}` ran no test",
                stage.name,
                command.args.join(" ")
            );
            let unmatched = crate::local_ci_filters::unmatched_filters(command, &output);
            ensure!(
                unmatched.is_empty(),
                "CI stage {}: `{}` ran no passing test for {:?}",
                stage.name,
                command.args.join(" "),
                unmatched
            );
        }
    }
    Ok(())
}

/// Capabilities the live smokes need, granted to the finished test processes only.
const LIVE_CAPABILITIES: &str = "+bpf,+perfmon,+sys_resource,+dac_read_search,+sys_nice";

fn current_ids() -> anyhow::Result<(u32, u32)> {
    let meta = fs::metadata("/proc/self")?;
    Ok((
        std::os::unix::fs::MetadataExt::uid(&meta),
        std::os::unix::fs::MetadataExt::gid(&meta),
    ))
}

/// Run a finished script as the same user with just the capabilities a live smoke needs, through
/// non-interactive sudo. Cargo and xtask never run as root; a skipped smoke is a failure.
fn run_live_script(
    root: &Path,
    script: &str,
    stage: &crate::process::supervisor::ExecutionPolicy,
) -> anyhow::Result<()> {
    let (uid, gid) = current_ids()?;
    println!("--- STAGE: live smoke {script} ---");
    let mut command = Command::new("sudo");
    command
        .args(["-n", "setpriv"])
        .arg(format!("--reuid={uid}"))
        .arg(format!("--regid={gid}"))
        .args(["--init-groups"])
        .arg(format!("--inh-caps={LIVE_CAPABILITIES}"))
        .arg(format!("--ambient-caps={LIVE_CAPABILITIES}"))
        .args(["--", "env"])
        .arg(format!(
            "PATH={}",
            std::env::var("PATH").unwrap_or_default()
        ))
        .arg(format!(
            "HOME={}",
            std::env::var("HOME").unwrap_or_default()
        ))
        .arg(format!("RUSTUP_TOOLCHAIN={}", rustup_toolchain()))
        .arg("RUST_LOG=info")
        .args(["bash", script])
        .current_dir(root);
    // Supervised: an owned process group with a deadline, so a hung smoke cannot be orphaned.
    let mut policy = stage.clone();
    policy.tee = false;
    let run = crate::process::supervisor::run(command, &policy).context(
        "sudo -n setpriv is required for the live smokes (non-interactive privilege only)",
    )?;
    print!("{}", run.stdout);
    eprint!("{}", run.stderr);
    match &run.outcome {
        crate::process::supervisor::Outcome::Exited(status) => {
            ensure!(status.success(), "{script} failed with {status}")
        }
        other => anyhow::bail!("{script} did not finish: {other:?}"),
    }
    ensure!(
        !run.stdout.contains("SKIP:"),
        "{script} skipped: the live smoke needs the capabilities this stage grants"
    );
    Ok(())
}

pub fn ci_live(root: &Path) -> anyhow::Result<()> {
    ensure!(cfg!(target_os = "linux"), "the live smokes require Linux");
    crate::owned_study::host::require_idle_host()?;
    let watch = crate::owned_study::host::HostWatch::beside(std::process::id());
    let mut policy = crate::process::stage_policy();
    policy.cancel = Some(watch.cancel_flag());
    watch.verdict(ci_live_stages(root, &policy))?;
    println!("ci-live: PASS");
    Ok(())
}

fn ci_live_stages(
    root: &Path,
    policy: &crate::process::supervisor::ExecutionPolicy,
) -> anyhow::Result<()> {
    let cargo =
        |args: &[&str]| crate::process::run_process_with_policy(root, "cargo", args, &[], policy);
    cargo(&["build", "-p", "stutter"])?;
    cargo(&["run", "-q", "-p", "xtask", "--", "privileged-ebpf-smoke"])?;
    run_live_script(root, "scripts/smoke/sleep_tree_churn.sh", policy)?;
    run_live_script(root, "scripts/smoke/record_minimal.sh", policy)?;
    // The real-controller shutdown gate (#178): SIGINT in the middle of an applied experiment.
    // The stress delegates its cgroup subtree with non-interactive sudo and drops back to this
    // user; the controller and cargo never run as root.
    cargo(&[
        "run",
        "-q",
        "-p",
        "xtask",
        "--",
        "soak",
        "controller-stop-stress",
        "--iterations",
        "12",
        "--stutter-bin",
        "target/debug/stutter",
    ])
}

/// The crate version, from the workspace metadata.
fn stutter_version(root: &Path) -> anyhow::Result<String> {
    let output = crate::process::run_process_capture_stdout(
        root,
        "cargo",
        &["metadata", "--no-deps", "--format-version", "1"],
    )?;
    let metadata: serde_json::Value = serde_json::from_str(&output)?;
    metadata["packages"]
        .as_array()
        .and_then(|packages| packages.iter().find(|p| p["name"] == "stutter"))
        .and_then(|package| package["version"].as_str())
        .map(str::to_owned)
        .context("the stutter package has no version")
}

/// Build, package and verify the release locally (the release workflow's whole job).
///
/// The package is built and verified in a staging directory beside the destination and installed
/// only once it verified, so a failed rerun leaves the previous verified result in place.
pub fn release_check(
    root: &Path,
    out: Option<&Path>,
    expected_tag: Option<&str>,
) -> anyhow::Result<()> {
    let destination = Destination::resolve(root, out);
    destination.preflight()?;
    let messages = run_process_capture_stdout(root, "cargo", RELEASE_BUILD)?;
    if let Some(tag) = expected_tag {
        let version = stutter_version(root)?;
        ensure!(
            tag == format!("v{version}"),
            "tag {tag} does not match crate version v{version}"
        );
    }
    let object = built_ebpf_object(&messages)
        .context("cargo reported no single eBPF object for this build; refusing to release")?;
    let head = run_process_capture_stdout(root, "git", &["rev-parse", "HEAD"])?;
    let staging = Staging::create(&destination)?;
    let staging_text = staging.path().to_string_lossy().into_owned();
    let object_text = object.to_string_lossy().into_owned();
    // Through cargo, not `current_exe`: an earlier stage of `ci-all` rebuilds this very binary,
    // after which the running file is a deleted inode and cannot be executed by path.
    run_process(
        root,
        "cargo",
        &[
            "run",
            "-q",
            "-p",
            "xtask",
            "--",
            "release-package",
            "--binary",
            "target/release/stutter",
            "--bpf-object",
            &object_text,
            "--out",
            &staging_text,
        ],
    )?;
    crate::release_package::verify_just_built(root, &staging_text, head.trim())?;
    staging.install(&destination)?;
    println!("release-check: PASS ({})", destination.path().display());
    Ok(())
}

pub fn ci_all(root: &Path, out: Option<&Path>) -> anyhow::Result<()> {
    ci(root, None)?;
    ci_live(root)?;
    release_check(root, out, None)?;
    println!("ci-all: PASS");
    Ok(())
}

/// Point this checkout's hooks at the repository's own and verify they can run.
pub fn setup(root: &Path) -> anyhow::Result<()> {
    for hook in ["pre-commit", "pre-push"] {
        let path = root.join(".githooks").join(hook);
        ensure!(path.is_file(), "{} is missing", path.display());
        let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path)?.permissions());
        ensure!(mode & 0o111 != 0, "{} is not executable", path.display());
    }
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".githooks"])
        .current_dir(root)
        .status()?;
    ensure!(status.success(), "git config core.hooksPath failed");
    println!("setup-local-ci: core.hooksPath = .githooks");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_filtered_test_command_that_runs_nothing_is_recognised() {
        assert!(names_tests(&spec(
            "cargo",
            &["test", "-p", "x", "--lib", "filter"]
        )));
        assert!(names_tests(&spec(
            "cargo",
            &["test", "-p", "x", "--", "a::b"]
        )));
        assert!(!names_tests(&spec("cargo", &["test", "-p", "x"])));
        assert!(!names_tests(&spec("cargo", &["clippy", "-p", "x"])));
        let output = "test result: ok. 0 passed; 0 failed\ntest result: ok. 2 passed; 0 failed\n";
        assert_eq!(tests_passed(output), 2);
        assert_eq!(tests_passed("running 0 tests\n"), 0);
    }

    #[test]
    fn a_whole_campaign_deadline_is_shared_across_stages() {
        // The first stage is short against a generous budget, so a loaded host cannot push the
        // failure onto it; the second could never finish inside what the first left, and a stage
        // with an unshared budget would instead run to its own end and the test would not fail.
        const FIRST: &[CommandSpec] = &[spec("sh", &["-c", "sleep 0.2"])];
        const SECOND: &[CommandSpec] = &[spec("sh", &["-c", "sleep 60"])];
        let first = Stage {
            name: "first",
            commands: FIRST,
        };
        let second = Stage {
            name: "second",
            commands: SECOND,
        };
        let result = run_stages(
            Path::new("."),
            &[&first, &second],
            std::time::Duration::from_secs(3),
        );
        let error = format!("{:#}", result.unwrap_err());
        assert!(error.contains("CI stage second"), "{error}");
        assert!(error.contains("exceeded its deadline"), "{error}");
    }

    fn text(command: &CommandSpec) -> String {
        format!("{} {}", command.program, command.args.join(" "))
    }

    fn all_commands() -> Vec<String> {
        CI_STAGES
            .iter()
            .flat_map(|stage| stage.commands.iter())
            .map(text)
            .collect()
    }

    /// Every command the retired hosted workflow ran, so deleting it drops no coverage.
    #[test]
    fn the_stages_cover_every_command_of_the_retired_hosted_workflow() {
        let retired = [
            "bash scripts/smoke/build.sh",
            "cargo run -q -p xtask -- no-allow-attrs",
            "cargo run -q -p xtask -- dependency-hygiene",
            "cargo test -p stutter --lib autotune::objective",
            "cargo run -q -p xtask -- objective-docs --check",
            "cargo run -q -p xtask -- capability-check",
            "bash scripts/smoke/offline_recommendation.sh",
            "bash scripts/smoke/advisor_offline.sh",
            "cargo test -p xtask validation_campaign",
            "cargo test -p stutter-validation-runner",
            "cargo test -p xtask validation_campaign::tests::kernels",
            "cargo test -p xtask -- validation_campaign::tests::scenarios validation_campaign::tests::capture_exec validation_campaign::tests::corpus validation_campaign::tests::frame_score validation_campaign::tests::overhead_real validation_campaign::tests::workloads",
            // The retired workflow's `repo_pr` tests are the `landing` tests now: the pull-request
            // flow was replaced by local landing.
            "cargo test -p xtask -- validation_campaign::tests::landing validation_campaign::tests::integration validation_campaign::tests::policy validation_campaign::tests::policy_tasks validation_campaign::tests::release",
            "cargo test -p xtask -- diagnosis_calibration capability_check",
            "bash scripts/check-autotune-safety.sh",
            "cargo test -p stutter --lib startup_recovery",
            "cargo test -p stutter --lib prepared",
            "cargo test -p stutter --lib fault_reporting",
            "cargo test -p stutter autotune::simulation",
            "cargo test -p stutter actions::runner::tests",
            "cargo test -p stutter daemon::policy::tests",
            "cargo test -p stutter watchdog",
            "cargo test -p stutter soak",
            "cargo test -p stutter service",
            "cargo test -p stutter release",
            "cargo test -p stutter acceptance",
            "cargo test -p stutter architecture_tests",
            "cargo test -p stutter artifact_contract_tests",
            "cargo test -p stutter validation_corpus",
        ];
        let commands = all_commands();
        for command in retired {
            assert!(commands.iter().any(|c| c == command), "missing: {command}");
        }
    }

    #[test]
    fn the_full_ci_also_runs_the_policy_and_the_whole_xtask_suite() {
        let commands = all_commands();
        assert!(commands.iter().any(|c| c.ends_with("local-ci-policy")));
        assert!(commands.iter().any(|c| c == "cargo test -p xtask"));
        assert_eq!(CI_STAGES[0].name, "policy");
    }

    #[test]
    fn stage_names_are_unique_and_a_missing_stage_is_an_error() {
        let mut names: Vec<&str> = CI_STAGES.iter().map(|stage| stage.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), CI_STAGES.len());
        assert!(ci(Path::new("."), Some("no-such-stage")).is_err());
    }

    #[test]
    fn nothing_in_the_ci_runs_as_root_or_needs_a_hosted_service() {
        for command in all_commands() {
            assert!(!command.starts_with("sudo"), "{command}");
            assert!(!command.contains("gh "), "{command}");
        }
    }
}

#[cfg(test)]
#[path = "local_ci_hook_tests.rs"]
mod hook_tests;
