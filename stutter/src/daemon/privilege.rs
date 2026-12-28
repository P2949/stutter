use std::{
    fmt, fs,
    io::Write,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::Context;

#[cfg(test)]
use crate::{
    actions::TaskIdentity,
    autotune::planning::candidate::CandidateAction,
    daemon_policy::{DaemonPolicy, DaemonPolicyContext},
};
use crate::{
    actions::{RollbackToken, runner::ActionRunPolicy},
    autotune::{
        apply::{executor_for_apply_candidate, executor_for_candidate_preview},
        planning::{
            candidate::{ApplyEligibility, try_promote_to_apply_candidate},
            dry_run::CandidateDryRunRecord,
        },
    },
    daemon_policy::{ActionDescriptor, PolicyIntent},
};

mod accept;
mod allowlist;
mod audit;
mod bounded;
mod error;
mod exchange;
#[cfg(test)]
mod fence_status_tests;
mod in_process;
#[cfg(test)]
mod live_fence_tests;
mod model;
#[path = "../../../shared/linux_peer/ffi.rs"]
mod peer;
pub mod research_export;
mod revalidate;
mod service_targets;
mod service_tokens;
mod socket;
mod syscall;
pub(crate) use syscall::connect as connect_before;
#[cfg(test)]
pub(crate) use syscall::tests::full_listener;
mod validation_fence;
mod worker;
mod worker_lifecycle;
mod worker_protocol;
pub use allowlist::PrivilegeCommandAllowlist;
pub(crate) use audit::{CandidateBoundaryAuditInput, PrivilegeBoundaryAuditInput};
pub use audit::{PrivilegeAuditSink, privileged_operation_audit_event};
pub(crate) use bounded::controller_uid;
pub use bounded::run_privileged_service_worker;
pub(crate) use error::PrivilegedWorkerError;
#[cfg(test)]
pub(crate) use exchange::set_commit_timeout_for_tests;
pub use in_process::InProcessPrivilegedActionService;
pub use model::*;
pub(crate) use revalidate::revalidate_candidate_targets;
pub use socket::UnixSocketPrivilegedActionService;
pub use worker::{
    default_privileged_worker_socket_path, run_privileged_worker,
    run_privileged_worker_with_service,
};
#[cfg(test)]
pub(crate) use worker::{
    execute_privileged_worker_request, execute_privileged_worker_request_with_audit_sink,
};
pub use worker_lifecycle::PrivilegedWorkerHandle;
pub(crate) use worker_lifecycle::wait_for_privileged_worker_socket_with_timing;

/// The commit barrier of a two-phase apply.
pub type PreparedHook<'a> = dyn FnMut(&RollbackToken) -> anyhow::Result<()> + 'a;

/// Typed worker refusals the bounded research archive can prove happened before prepare or mutation.
pub(crate) const RESEARCH_PREWRITE_REFUSALS: &[&str] = &[
    "system_wide_operation_not_allowlisted",
    "privileged_worker_candidate_plan_manual_only",
    "privileged_worker_candidate_plan_not_executable",
    "privileged_worker_candidate_plan_metadata_mismatch",
    "candidate_plan_descriptor_mismatch",
    "candidate_plan_objective_mismatch",
    "candidate_plan_operation_mismatch",
];

pub trait PrivilegedActionService: fmt::Debug + Send + Sync {
    /// True while the bounded service still has a worker-issued token it could not settle.
    fn recovery_degraded(&self) -> bool {
        false
    }
    /// Archive an exact typed worker refusal when this backend has the root-owned research export.
    /// Implementations without that export deliberately do nothing.
    fn record_research_refusal(
        &self,
        _request: &PrivilegedWorkerRequest,
        _response: &PrivilegedWorkerResponse,
    ) {
    }
    fn dry_run_candidate(
        &self,
        request: CandidateApplyRequest,
    ) -> anyhow::Result<CandidateDryRunRecord>;
    fn apply_candidate(&self, request: CandidateApplyRequest) -> anyhow::Result<ApplyResult>;
    /// Two-phase apply (see `PrivilegedWorkerRequest::ApplyPrepared`): `prepared` runs with the
    /// durable rollback token after preparation and before the first mutable write; returning an
    /// error aborts with no mutation.
    fn apply_candidate_prepared(
        &self,
        request: CandidateApplyRequest,
        prepared: &mut PreparedHook<'_>,
    ) -> anyhow::Result<ApplyResult> {
        let _ = (request, prepared);
        Err(PrivilegedWorkerError::PreparedApplyUnsupported.into())
    }
    fn rollback(&self, request: RollbackRequest) -> anyhow::Result<RollbackResult>;
    /// Settles every token this service itself issued and has not yet restored, taking no
    /// caller-supplied data. Returns how many were outstanding.
    fn settle_issued_tokens(
        &self,
        policy: &crate::daemon_policy::DaemonPolicy,
    ) -> anyhow::Result<usize> {
        let _ = policy;
        Err(PrivilegedWorkerError::SettleIssuedTokensUnsupported.into())
    }
    /// The worker's own, current reading of its validation fence (read-only).
    fn fence_status(&self) -> anyhow::Result<FenceReport> {
        Err(PrivilegedWorkerError::FenceStatusUnsupported.into())
    }
}

fn stable_error_reason_code(message: &str) -> String {
    message
        .split_once(':')
        .map(|(code, _)| code.trim())
        .filter(|code| {
            !code.is_empty()
                && code
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        })
        .unwrap_or("privileged_worker_request_failed")
        .to_owned()
}

mod serde_u128_string {
    use serde::{Deserialize, Deserializer, Serializer, de};

    pub fn serialize<S>(value: &u128, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&value.to_string())
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<u128, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        value.parse().map_err(de::Error::custom)
    }
}

fn validate_candidate_plan_request(
    request: &CandidateApplyRequest,
    intent: PolicyIntent,
) -> anyhow::Result<()> {
    const MAX_CANDIDATE_PLAN_AGE_NANOS: u128 = 30_000_000_000;
    // The wall clock may be stepped back slightly between planning and this check.
    const MAX_CANDIDATE_PLAN_AHEAD_NANOS: u128 = 1_000_000_000;
    let now = crate::audit::unix_nanos_now();
    // A date ahead of the clock would read as age zero for as long as the caller liked.
    let ahead_ns = request.plan.created_unix_nanos.saturating_sub(now);
    if ahead_ns > MAX_CANDIDATE_PLAN_AHEAD_NANOS {
        return Err(PrivilegedWorkerError::FutureDatedCandidatePlan { ahead_ns }.into());
    }
    let age_ns = now.saturating_sub(request.plan.created_unix_nanos);
    // The request comes across worker IPC. A caller may ask for a shorter lease, but cannot
    // disable freshness checks or extend the product's maximum target-identity window.
    let max_age_ns = if request.max_plan_age_nanos == 0 {
        MAX_CANDIDATE_PLAN_AGE_NANOS
    } else {
        request.max_plan_age_nanos.min(MAX_CANDIDATE_PLAN_AGE_NANOS)
    };

    if age_ns > max_age_ns {
        return Err(PrivilegedWorkerError::StaleCandidatePlan {
            age_ns,
            max_ns: max_age_ns,
        }
        .into());
    }

    let live_descriptor = request.plan.candidate.descriptor();
    if live_descriptor.action_id != request.plan.descriptor.action_id
        || live_descriptor.action_kind != request.plan.descriptor.action_kind
        || live_descriptor.safety_class != request.plan.descriptor.safety_class
        || live_descriptor.effect_scope != request.plan.descriptor.effect_scope
    {
        return Err(PrivilegedWorkerError::CandidatePlanDescriptorMismatch.into());
    }

    if request.plan.objective != request.plan.candidate.objective() {
        return Err(PrivilegedWorkerError::CandidatePlanObjectiveMismatch.into());
    }

    if request.plan.operation != request.plan.candidate.operation_kind() {
        return Err(PrivilegedWorkerError::CandidatePlanOperationMismatch.into());
    }

    if request.plan.evidence_count == 0
        && request.plan.candidate.evidence().is_empty()
        && request.plan.candidate.action_kind() != "cpu_affinity_profile"
    {
        return Err(PrivilegedWorkerError::CandidatePlanMissingEvidence.into());
    }

    if request
        .plan
        .descriptor
        .effect_scope
        .is_system_wide_resource()
        && !request
            .policy
            .system_wide_allowlist
            .allows_operation(request.plan.operation.as_str())
    {
        return Err(PrivilegedWorkerError::SystemWideOperationNotAllowlisted {
            operation: request.plan.operation.as_str().to_owned(),
        }
        .into());
    }

    request
        .policy
        .check_action_with_context(intent, &request.plan.descriptor, &request.context)?;

    Ok(())
}

#[cfg(test)]
#[path = "privilege/tests/mod.rs"]
mod tests;
