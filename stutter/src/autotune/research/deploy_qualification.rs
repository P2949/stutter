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
                || smoke.finished_unix > receipt.captured_unix =>
        {
            missing.push("ProductionSmokeNotPassed");
        }
        Some(smoke) if !smoke.steam_tool_registered => missing.push("SteamToolNotRegistered"),
        Some(_) => {}
    }
    if receipt.toplevel.is_none() {
        missing.push("SystemClosureNotBound");
    }
    if receipt.rollback_toplevel.is_none() || receipt.rollback_toplevel == receipt.toplevel {
        missing.push("RollbackGenerationNotRetained");
    }
    match review {
        None => missing.push("NixValidationAndActivationNotReviewed"),
        Some(review) if Some(&review.toplevel) != receipt.toplevel.as_ref() => {
            missing.push("DeploymentReviewOfAnotherSystem");
        }
        Some(review)
            if review.nix_validation_exit_status != 0
                || !review.activation_scope_accepted
                || review.nix_validation_receipt_sha256.len() != 64 =>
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
        steam_tool_registered: result["cases"].as_array().is_some_and(|cases| {
            cases.iter().any(|case| {
                case["name"] == STEAM_TOOL_CASE
                    && case["status"] == "PASS"
                    && text(&case["detail"]).starts_with(STEAM_TOOL_RUNS)
            })
        }),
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
        std::fs::read_to_string(file).is_ok_and(|text| text.contains(&unit.exec_path))
    });
    (named && !units.is_empty()).then(|| toplevel.to_string_lossy().into_owned())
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
pub fn gather(receipt: &mut DeployReceipt, smoke_dir: Option<&Path>) -> anyhow::Result<()> {
    receipt.smoke = smoke_dir.map(read_smoke).transpose()?;
    receipt.toplevel = bound_toplevel(Path::new("/run/current-system"), &receipt.units);
    receipt.rollback_toplevel = previous_generation(Path::new("/nix/var/nix/profiles"));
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
