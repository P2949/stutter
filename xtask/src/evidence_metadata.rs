//! Provenance shared by every producer of canonical evidence (live acceptance and the soak): the
//! clean-source/binary/harness/environment record that `evidence-export` copies into a bundle, and
//! the `result.json` writer that refuses a result whose identity disagrees with it.
use std::{fs, path::Path, process::Command};

use anyhow::{Context, ensure};
use serde_json::{Value, json};

/// Short-run production-controller acceptance of the graduated operations.
pub(crate) const SUITE_AUTOTUNE_SMOKE: &str = "live_autotune_smoke";
/// The coverage-qualified real-system bounded-controller soak (minimum 8 h dwell, complete
/// deterministic cycles, repeated coverage of every fault kind, zero violations) that graduates
/// the bounded controller.
pub(crate) const SUITE_AUTOTUNE_SOAK: &str = "live_autotune_soak";
pub(crate) const SUITE_BOUNDED_SERVICE: &str = "live_bounded_service";
/// Targeted acceptance of the same service: its own identity, never the endurance suite.
pub(crate) const SUITE_BOUNDED_SERVICE_ACCEPTANCE: &str = "live_bounded_service_acceptance";
/// The short exact-build smoke of the installed production service, run per release candidate.
pub(crate) const SUITE_PACKAGED_SERVICE_SMOKE: &str = "live_packaged_service_smoke";
/// Calibration and holdout evidence for an objective's decision rule.
pub(crate) const SUITE_COMPILE_OBJECTIVE: &str = "live_compile_objective";
pub(crate) const SUITE_FRAME_OBJECTIVE: &str = "live_frame_objective";

pub(crate) fn unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Where the source identity comes from. A live suite reads the checkout it runs in; a soak is
/// bound to the commit it was initialised at, which may no longer be `HEAD` when it is verified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Source<'a> {
    Checkout,
    Bound { commit: &'a str, dirty: bool },
}

fn sha256_of(path: &Path) -> anyhow::Result<String> {
    let output = Command::new("sha256sum").arg("--").arg(path).output()?;
    ensure!(output.status.success(), "hashing {} failed", path.display());
    Ok(String::from_utf8(output.stdout)?
        .split_whitespace()
        .next()
        .context("missing digest")?
        .to_owned())
}

/// `git status` runs the content filters the configuration names, with this process's privileges. The campaign user's
/// repository configuration is theirs to write, so one that defines a filter is refused (YX-01).
fn refuse_repository_filters(root: &Path) -> anyhow::Result<()> {
    let output = Command::new("git")
        .args([
            "config",
            "--show-scope",
            "--includes",
            "--get-regexp",
            "^filter\\.",
        ])
        .current_dir(root)
        .output()?;
    // Status 1 is git's "no such key".
    ensure!(
        matches!(output.status.code(), Some(0 | 1)),
        "the git configuration could not be read"
    );
    let listed = String::from_utf8_lossy(&output.stdout);
    ensure!(
        !listed
            .lines()
            .any(|line| line.starts_with("local") || line.starts_with("worktree")),
        "the repository configuration defines a content filter; metadata is not collected"
    );
    Ok(())
}

#[cfg(test)]
mod filter_tests {
    use super::*;

    #[test]
    fn a_repository_that_names_a_content_filter_is_refused_before_git_reads_its_work_tree() {
        let root = std::env::temp_dir().join(format!("stutter-filter-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&root)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        git(&["init", "-q"]);
        refuse_repository_filters(&root).unwrap();
        git(&["config", "filter.x.clean", "touch ran"]);
        let error = refuse_repository_filters(&root).unwrap_err();
        assert!(error.to_string().contains("content filter"), "{error:#}");
        fs::remove_dir_all(&root).unwrap();
    }
}

/// The environment record of one capture. It is returned even when the source is dirty or the
/// binaries do not match; `require_clean` is the gate that refuses to publish such a capture.
pub(crate) fn capture(
    root: &Path,
    binary: &Path,
    suite: &str,
    evidence_kind: &str,
    source: Source<'_>,
) -> anyhow::Result<Value> {
    let run = |program: &str, argv: &[&str]| -> anyhow::Result<String> {
        let mut command = Command::new(program);
        // The repository's own configuration must not name a program for this process to run.
        if program == "git" {
            command.args([
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
            ]);
        }
        let output = command.args(argv).current_dir(root).output()?;
        ensure!(output.status.success(), "metadata command {program} failed");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    };
    let captured_unix_ms = unix_ms();
    refuse_repository_filters(root)?;
    let (commit, short, dirty) = match source {
        Source::Checkout => (
            run("git", &["rev-parse", "HEAD"])?,
            run("git", &["rev-parse", "--short", "HEAD"])?,
            // A submodule has its own configuration, which is not looked at: git is kept out of its work tree.
            !run(
                "git",
                &["status", "--porcelain", "--ignore-submodules=dirty"],
            )?
            .is_empty(),
        ),
        Source::Bound { commit, dirty } => {
            run("git", &["cat-file", "-e", &format!("{commit}^{{commit}}")])
                .context("the bound source commit is not in this repository")?;
            (
                commit.to_owned(),
                commit.chars().take(8).collect::<String>(),
                dirty,
            )
        }
    };
    let version = Command::new(binary).arg("--version").output()?;
    ensure!(version.status.success(), "binary version command failed");
    let version = String::from_utf8(version.stdout)?.trim().to_owned();
    let source_matches_binary =
        crate::validation_campaign::repository::reports_revision(&version, &commit);
    let linked_library_version = stutter::api::build_version();
    let source_matches_harness = version == format!("stutter {linked_library_version}");
    let harness_hash = sha256_of(&std::env::current_exe()?)?;
    // Keep the digest only: absolute checkout and user paths are not provenance.
    let digest = sha256_of(binary)?;
    let os = fs::read_to_string("/etc/os-release")?
        .lines()
        .filter(|line| line.starts_with("ID=") || line.starts_with("VERSION_ID="))
        .collect::<Vec<_>>()
        .join("\n");
    let cpu_model = fs::read_to_string("/proc/cpuinfo")?
        .lines()
        .find_map(|line| {
            line.strip_prefix("model name").and_then(|tail| {
                tail.split_once(':')
                    .map(|(_, value)| value.trim().to_owned())
            })
        });
    Ok(
        json!({"schema_version":1,"commit":commit,"binary_version":version,"binary_commit":commit_named_by(&version),"source_matches_binary":source_matches_binary,
        "source_dirty":dirty,"binary_sha256":digest,"kernel_release":fs::read_to_string("/proc/sys/kernel/osrelease")?.trim(),
        "proc_version":fs::read_to_string("/proc/version")?.trim(),"distribution":os,"cpu_model":cpu_model,
        "cpu_online":fs::read_to_string("/sys/devices/system/cpu/online")?.trim(),
        "rust":run("rustc", &["-Vv"] )?,"cargo_lock_sha256":run("sha256sum", &["Cargo.lock"] )?.split_whitespace().next(),
        "evidence_kind":evidence_kind,"suite":suite,"linked_library_version":linked_library_version,"source_matches_harness":source_matches_harness,"harness_sha256":harness_hash,
        "captured_unix_ms":captured_unix_ms,"capture_id":format!("{suite}-{short}-{captured_unix_ms}"),
        "gpu_relevant":false,
        "artifact_schema":{"evidence_result":1,"session":stutter::api::recorder::SESSION_SCHEMA_VERSION.get(),
            "controller_journal":stutter::api::autotune::controller_journal::CONTROLLER_JOURNAL_SCHEMA_VERSION,"restore_state":1}}),
    )
}

/// Refuses a capture that could not become publishable evidence.
/// The whole commit a version line such as `stutter 0.2.0 (git <40 hex>)` names, if it names one.
fn commit_named_by(version: &str) -> Option<&str> {
    // A build of a changed tree is not the commit it started from.
    if version.contains("-dirty") {
        return None;
    }
    let after = version.split_once("(git ")?.1;
    let commit = after.split([')', ' ', '-']).next()?;
    (commit.len() == 40 && commit.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(commit)
}

pub(crate) fn require_clean(environment: &Value) -> anyhow::Result<()> {
    ensure!(
        environment["source_dirty"] == false,
        "acceptance requires a clean committed source tree"
    );
    ensure!(
        environment["source_matches_binary"] == true,
        "binary revision differs from source; rebuild stutter before acceptance"
    );
    ensure!(
        environment["source_matches_harness"] == true,
        "xtask linked library differs from source/CLI; rebuild both binaries"
    );
    Ok(())
}

/// Writes `environment.json` (kept even for a refused capture, so the refusal is inspectable).
pub(crate) fn write_environment(out: &Path, environment: &Value) -> anyhow::Result<()> {
    fs::write(
        out.join("environment.json"),
        serde_json::to_vec_pretty(environment)?,
    )?;
    Ok(())
}

/// Writes `result.json` with the suite identity injected, refusing to publish a result whose
/// suite differs from the already-written `environment.json`.
pub(crate) fn write_result(out: &Path, suite: &str, mut result: Value) -> anyhow::Result<()> {
    result["suite"] = json!(suite);
    result["finished_unix_ms"] = json!(unix_ms());
    if let Ok(bytes) = fs::read(out.join("environment.json")) {
        let environment: Value = serde_json::from_slice(&bytes)?;
        result["capture_id"] = environment["capture_id"].clone();
        result["captured_unix_ms"] = environment["captured_unix_ms"].clone();
        ensure!(
            environment["evidence_kind"] == result["evidence_kind"],
            "environment.json evidence_kind differs from the result"
        );
        ensure!(
            environment["suite"] == result["suite"],
            "environment.json suite {} differs from result suite {}",
            environment["suite"],
            result["suite"]
        );
    }
    fs::write(out.join("result.json"), serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_soak_suites_belong_to_the_canonical_vocabulary() {
        for suite in [
            SUITE_AUTOTUNE_SMOKE,
            SUITE_AUTOTUNE_SOAK,
            SUITE_BOUNDED_SERVICE,
            SUITE_BOUNDED_SERVICE_ACCEPTANCE,
            SUITE_PACKAGED_SERVICE_SMOKE,
            SUITE_COMPILE_OBJECTIVE,
            SUITE_FRAME_OBJECTIVE,
        ] {
            assert!(crate::evidence_bundle::KNOWN_SUITES.contains(&suite));
        }
    }
}
