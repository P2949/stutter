//! What G8 needs beyond "these processes are this binary" (PLAN G8 and P10, Audit 51 A51-02): a passing smoke of the
//! installed service on this very build, the system closure the units come from, a retained earlier generation to go
//! back to, and the owner's review of the Nix validation and of what activation touched. Each missing part has its own
//! blocker. The review record is the owner's to write; nothing here writes one.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::deploy_receipt::{DeployReceipt, UnitReceipt};

const SMOKE_SUITE: &str = "live_packaged_service_smoke";
/// The smoke case on Steam's registration, and how its detail begins when a tool is there.
const STEAM_TOOL_CASE: &str = "steam_registered_dispatcher_runs_the_pinned_build";
const STEAM_TOOL_RUNS: &str = "Steam's tool runs ";
const MAX_SMOKE_RESULT_BYTES: u64 = 8 * 1024 * 1024;
/// A smoke older than this at capture says too little about the host the receipt describes.
const MAX_SMOKE_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;

/// Cases without which a run is not whole: every case each run of the suite reaches. The revert case, which only a
/// reverted candidate reaches, is not listed, and the Steam case is judged on its own.
const REQUIRED_CASES: [&str; 45] = [
    "root_ledger_readable_through_sudo",
    "controller_running",
    "controller_declared_by_the_host",
    "controller_account",
    "controller_binary_is_immutable",
    "controller_binary_is_the_pinned_build",
    "controller_running_executable_is_the_pinned_build",
    "controller_process_identity",
    "controller_capabilities",
    "controller_no_new_privileges",
    "worker_running",
    "worker_declared_by_the_host",
    "worker_account",
    "worker_binary_is_immutable",
    "worker_binary_is_the_pinned_build",
    "worker_running_executable_is_the_pinned_build",
    "worker_process_identity",
    "worker_capabilities",
    "worker_acknowledges_the_deny_all_fence",
    "nothing_outstanding_before",
    "idle_controller_cpu_is_bounded",
    "idle_controller_memory_is_bounded",
    "an_idle_controller_changes_nothing",
    "no_stale_temporary_files_in_the_state_directory",
    "history_stays_bounded",
    "exit_interrupted_an_outstanding_applied_transaction",
    "exit_while_applied_had_a_physical_mutation",
    "exit_while_applied_settles_the_token",
    "no_action_is_started_on_an_exited_workload",
    "restart_stop_and_start_leave_a_clean_service",
    "controller_kill_interrupted_an_outstanding_applied_transaction",
    "controller_killed_while_applied_had_a_physical_mutation",
    "controller_restarts_as_a_new_process_after_a_kill",
    "controller_killed_while_applied_settles_the_token",
    "controller_killed_while_applied_restores_the_placement",
    "workload_discovered_and_mutated_through_the_worker",
    "the_mutation_was_physically_applied",
    "the_experiment_resolved",
    "tokens_settled_after_the_workload",
    "service_remains_active_with_nothing_outstanding",
    "controller_after_restarts_running_executable_is_the_pinned_build",
    "worker_after_restarts_running_executable_is_the_pinned_build",
    "controller_changed_only_the_disposable_fixtures",
    "evidence_was_read_completely",
    "validation_fence_released_only_after_settlement",
];

/// What a smoke run's own result says, with the digest of the file it was read from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmokeEvidence {
    pub result_sha256: String,
    pub suite: String,
    pub evidence_kind: String,
    pub status: String,
    pub binary_sha256: String,
    pub finished_unix: u64,
    /// Whether the run saw a research dispatcher registered with Steam, running the pinned build. The smoke itself
    /// passes on a host with none; a research deployment does not qualify on that.
    #[serde(default)]
    pub steam_tool_registered: bool,
    /// The run named each case once, every one passed, none of `REQUIRED_CASES` is absent and nothing blocked it.
    #[serde(default)]
    pub cases_clean: bool,
    /// The system closure that was running when the smoke ran.
    #[serde(default)]
    pub toplevel: Option<String>,
}

/// `deploy-review-<unix>.json`, written by the owner into the study directory after reading the activation preview and
/// the validation receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeployReview {
    pub reviewed_unix: u64,
    /// The system closure the review is about.
    pub toplevel: String,
    pub nix_validation_receipt_sha256: String,
    pub nix_validation_exit_status: i32,
    /// The units activation changed, restarted or reloaded were read and accepted.
    pub activation_scope_accepted: bool,
    /// The retained system closure the owner approves going back to.
    #[serde(default)]
    pub rollback_toplevel: String,
}

/// A SHA-256 in lower-case hex.
fn is_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The deployment as G8 judges it: identity is its own fact, and qualification is what is still missing beyond it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deployment {
    pub identity: bool,
    /// `None` when nothing was inspected.
    pub missing: Option<Vec<&'static str>>,
}

impl Deployment {
    pub fn blockers(&self) -> Vec<&'static str> {
        let identity = (!self.identity).then_some("DeploymentNotAttested");
        let rest = self
            .missing
            .clone()
            .unwrap_or_else(|| vec!["DeploymentQualificationNotInspected"]);
        identity.into_iter().chain(rest).collect()
    }
}

/// What the receipt and the review still lack for the binary `own`.
pub fn missing(
    receipt: &DeployReceipt,
    review: Option<&DeployReview>,
    own: &str,
) -> Vec<&'static str> {
    let mut missing = Vec::new();
    match &receipt.smoke {
        None => missing.push("ProductionSmokeMissing"),
        Some(smoke) if smoke.binary_sha256 != own => missing.push("ProductionSmokeOfAnotherBuild"),
        Some(smoke)
            if smoke.suite != SMOKE_SUITE
                || smoke.evidence_kind != "controlled_real"
                || smoke.status != "PASS"
                || !smoke.cases_clean
                || smoke.finished_unix > receipt.captured_unix =>
        {
            missing.push("ProductionSmokeNotPassed");
        }
        Some(smoke) if receipt.captured_unix - smoke.finished_unix > MAX_SMOKE_AGE_SECONDS => {
            missing.push("ProductionSmokeStale");
        }
        Some(smoke) if smoke.toplevel.is_none() || smoke.toplevel != receipt.toplevel => {
            missing.push("ProductionSmokeOfAnotherSystem");
        }
        Some(smoke) if !smoke.steam_tool_registered => missing.push("SteamToolNotRegistered"),
        Some(_) => {}
    }
    if receipt.toplevel.is_none() {
        missing.push("SystemClosureNotBound");
    }
    if receipt
        .units
        .iter()
        .any(|unit| !unit.undeclared_drop_ins.is_empty())
    {
        missing.push("UnitDropInNotDeclared");
    }
    // The closure to go back to is the one the owner approved, not merely the generation before this one.
    let approved = review.map(|review| review.rollback_toplevel.as_str());
    let retained = |closure: &str| {
        receipt.toplevel.as_deref() != Some(closure)
            && receipt
                .retained_toplevels
                .iter()
                .any(|held| held == closure)
    };
    let kept = match approved {
        Some(closure) => retained(closure),
        None => receipt.retained_toplevels.iter().any(|held| retained(held)),
    };
    if !kept {
        missing.push("RollbackGenerationNotRetained");
    }
    match review {
        None => missing.push("NixValidationAndActivationNotReviewed"),
        Some(review) if Some(&review.toplevel) != receipt.toplevel.as_ref() => {
            missing.push("DeploymentReviewOfAnotherSystem");
        }
        Some(review)
            if receipt.captured_unix.saturating_sub(review.reviewed_unix)
                > MAX_SMOKE_AGE_SECONDS =>
        {
            missing.push("DeploymentReviewStale");
        }
        Some(review)
            if review.nix_validation_exit_status != 0
                || !review.activation_scope_accepted
                || !is_digest(&review.nix_validation_receipt_sha256) =>
        {
            missing.push("DeploymentReviewRefused");
        }
        Some(_) => {}
    }
    missing
}

/// Reads `result.json` of a smoke evidence directory.
pub fn read_smoke(dir: &Path) -> anyhow::Result<SmokeEvidence> {
    let bytes =
        crate::bounded_file::read_bounded(&dir.join("result.json"), MAX_SMOKE_RESULT_BYTES)?;
    let result: Value = serde_json::from_slice(&bytes)?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Ok(SmokeEvidence {
        result_sha256: stutter_core::hash::sha256_hex(&bytes),
        suite: text(&result["suite"]),
        evidence_kind: text(&result["evidence_kind"]),
        status: text(&result["status"]),
        binary_sha256: text(&result["provenance"]["build_under_test_sha256"]),
        finished_unix: result["finished_unix_ms"].as_u64().unwrap_or(u64::MAX) / 1000,
        cases_clean: cases_clean(&result),
        toplevel: result["provenance"]["system_toplevel"]
            .as_str()
            .map(str::to_owned),
        steam_tool_registered: result["cases"].as_array().is_some_and(|cases| {
            cases.iter().any(|case| {
                case["name"] == STEAM_TOOL_CASE
                    && case["status"] == "PASS"
                    && text(&case["detail"]).starts_with(STEAM_TOOL_RUNS)
            })
        }),
    })
}

fn cases_clean(result: &Value) -> bool {
    let blocked = result["blocked_by"]
        .as_array()
        .is_some_and(|reasons| !reasons.is_empty());
    let Some(cases) = result["cases"].as_array() else {
        return false;
    };
    let mut names = std::collections::BTreeSet::new();
    !blocked
        && cases.iter().all(|case| {
            case["status"] == "PASS" && case["name"].as_str().is_some_and(|name| names.insert(name))
        })
        && REQUIRED_CASES.iter().all(|name| names.contains(name))
}

/// Whether the unit file starts exactly `executable`, not merely mentions it.
fn starts(unit_file: &str, executable: &str) -> bool {
    unit_file
        .lines()
        .filter_map(|line| line.trim().strip_prefix("ExecStart="))
        .any(|command| {
            command
                .trim_start_matches(['-', '@', '+', '!', ':'])
                .split_whitespace()
                .next()
                == Some(executable)
        })
}

/// The running system closure, when every unit's executable is named by that closure's own unit file.
pub fn bound_toplevel(current_system: &Path, units: &[UnitReceipt]) -> Option<String> {
    let toplevel = std::fs::canonicalize(current_system).ok()?;
    let named = units.iter().all(|unit| {
        let Some((name, instance)) = unit.unit.split_once('@') else {
            return false;
        };
        let kind = instance
            .rsplit_once('.')
            .map_or("service", |(_, kind)| kind);
        let file = toplevel
            .join("etc/systemd/system")
            .join(format!("{name}@.{kind}"));
        std::fs::read_to_string(file).is_ok_and(|text| starts(&text, &unit.exec_path))
    });
    (named && !units.is_empty()).then(|| toplevel.to_string_lossy().into_owned())
}

/// Every system closure a profile generation still holds.
pub fn retained_generations(profiles: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(profiles) else {
        return Vec::new();
    };
    let mut closures: Vec<String> = entries
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_name().to_str().is_some_and(|name| {
                name.strip_prefix("system-")
                    .and_then(|rest| rest.strip_suffix("-link"))
                    .is_some_and(|number| number.parse::<u64>().is_ok())
            })
        })
        .filter_map(|entry| std::fs::canonicalize(entry.path()).ok())
        .map(|closure| closure.to_string_lossy().into_owned())
        .collect();
    closures.sort();
    closures.dedup();
    closures
}

/// The closure of the generation before the current one, when its profile link still resolves.
pub fn previous_generation(profiles: &Path) -> Option<String> {
    let current = std::fs::read_link(profiles.join("system")).ok()?;
    let number: u64 = current
        .to_str()?
        .strip_prefix("system-")?
        .strip_suffix("-link")?
        .parse()
        .ok()?;
    let previous: PathBuf = profiles.join(format!("system-{}-link", number.checked_sub(1)?));
    Some(
        std::fs::canonicalize(previous)
            .ok()?
            .to_string_lossy()
            .into_owned(),
    )
}

/// What the administrator's capture adds to the receipt about the units it has just read.
/// What `nixos-version` of the system at `system` says it was built from. It is a file of that closure.
fn configuration_revision(system: &Path) -> Option<String> {
    let version = std::fs::canonicalize(system.join("sw/bin/nixos-version")).ok()?;
    let output = std::process::Command::new(version)
        .arg("--json")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success() && output.stdout.len() <= 64 * 1024)?;
    serde_json::from_slice::<Value>(&output.stdout).ok()?["configurationRevision"]
        .as_str()
        .map(str::to_owned)
}

pub fn gather(receipt: &mut DeployReceipt, smoke_dir: Option<&Path>) -> anyhow::Result<()> {
    receipt.smoke = smoke_dir.map(read_smoke).transpose()?;
    receipt.toplevel = bound_toplevel(Path::new("/run/current-system"), &receipt.units);
    // Of the closure just bound, not of whatever is current by now.
    receipt.configuration_revision = receipt
        .toplevel
        .as_deref()
        .and_then(|toplevel| configuration_revision(Path::new(toplevel)));
    receipt.rollback_toplevel = previous_generation(Path::new("/nix/var/nix/profiles"));
    receipt.retained_toplevels = retained_generations(Path::new("/nix/var/nix/profiles"));
    Ok(())
}

/// A capture by root into a user's study leaves the record owned by that user.
pub fn hand_to_owner(study: &std::fs::File, name: &str, uid: u32, gid: u32) -> anyhow::Result<()> {
    let written = crate::syscall::openat_nofollow(std::os::fd::AsFd::as_fd(study), name)?;
    std::os::unix::fs::fchown(&written, Some(uid), Some(gid))?;
    Ok(())
}

#[cfg(test)]
impl Deployment {
    /// Nothing missing beyond identity.
    pub(crate) fn complete(identity: bool) -> Self {
        Self {
            identity,
            missing: Some(Vec::new()),
        }
    }
}

#[cfg(test)]
#[path = "deploy_qualification_tests.rs"]
mod tests;
