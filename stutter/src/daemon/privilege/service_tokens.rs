//! Root-owned record of issued service tokens. A private socket authenticates the controller;
//! only this durable ledger authorizes privileged restoration of caller-supplied token data.
use std::{
    num::NonZeroU64,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use serde::{Deserialize, Serialize};

use super::*;

#[derive(Debug)]
pub(super) struct ServiceActionService {
    inner: InProcessPrivilegedActionService,
    ledger: PathBuf,
    targets: super::service_targets::ServiceTargets,
    /// The narrow, controller-readable export of this worker's transaction lifecycle for a research campaign.
    export: super::research_export::ResearchExport,
    recovery_degraded: AtomicBool,
}

/// Settled tokens the ledger keeps as tombstones, so that a repeated restore of a recent token
/// stays an idempotent no-op. Older settled entries are dropped when a token is recorded, which
/// keeps every rewrite of the ledger bounded; the recovery audit keeps their history. A token that
/// is still outstanding is never dropped.
const SETTLED_RETAINED: usize = 512;

/// Drops the oldest settled tokens beyond [`SETTLED_RETAINED`], leaving every outstanding token
/// and the order of the rest untouched.
fn compact_settled(tokens: &mut Vec<IssuedToken>) {
    let mut surplus = tokens
        .iter()
        .filter(|issued| issued.restored)
        .count()
        .saturating_sub(SETTLED_RETAINED);
    if surplus == 0 {
        return;
    }
    tokens.retain(|issued| {
        if issued.restored && surplus > 0 {
            surplus -= 1;
            return false;
        }
        true
    });
}

/// Distinct for every apply of every worker process, so no two issue the same restore data.
/// A settled affinity token has nothing left to restore, so its restore file is not kept.
fn discard_restore_file(token: &RollbackToken) {
    if let RollbackToken::CpuAffinityRestoreFile { path, .. } = token {
        crate::autotune::live_experiment::discard_experiment_restore_file(path);
    }
}

fn next_transaction_id() -> NonZeroU64 {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seed = format!(
        "{}-{}-{}",
        std::process::id(),
        crate::audit::unix_nanos_now(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    );
    let digest = stutter_core::hash::sha256_hex(seed.as_bytes());
    u64::from_str_radix(&digest[..16], 16)
        .ok()
        .and_then(NonZeroU64::new)
        .unwrap_or(NonZeroU64::MIN)
}

#[derive(Serialize, Deserialize)]
struct IssuedToken {
    boot_id: String,
    token: RollbackToken,
    plan: PrivilegedWorkerCandidatePlan,
    #[serde(default)]
    restored: bool,
}

impl ServiceActionService {
    pub(super) fn new(home: &Path, uid: u32, cgroup: Option<PathBuf>) -> Self {
        Self {
            inner: InProcessPrivilegedActionService::default(),
            ledger: home.join("issued-tokens.json"),
            targets: super::service_targets::ServiceTargets::new(uid, cgroup)
                .with_fence(home.join(super::validation_fence::FENCE_FILE), 0),
            export: super::research_export::ResearchExport::disabled(),
            recovery_degraded: AtomicBool::new(false),
        }
    }

    /// Export the transaction lifecycle into `dir`, the worker's runtime directory (writable only by this worker),
    /// readable by `reader` alone. The root-private home and audit stay private.
    pub(super) fn with_research_export(mut self, dir: &Path, reader: u32) -> Self {
        self.export = super::research_export::ResearchExport::in_dir(dir).readable_by(reader);
        self
    }

    /// One lifecycle record for the transaction `token` belongs to. Never fails the worker.
    fn export_event(
        &self,
        event: super::research_export::Event,
        token: &RollbackToken,
        plan: &PrivilegedWorkerCandidatePlan,
        boot_id: &str,
        success: bool,
    ) {
        use crate::autotune::planning::candidate::CandidateAction;
        let process =
            plan.clone()
                .into_plan_request()
                .ok()
                .and_then(|request| match request.candidate {
                    CandidateAction::CpuAffinityProfile { plan } => plan
                        .tree_starttime_ticks
                        .map(|ticks| (plan.tree_pid, ticks)),
                    CandidateAction::CgroupPlacement { plan } => {
                        plan.target_root_pid.zip(plan.target_root_starttime_ticks)
                    }
                    _ => None,
                });
        self.export.record(super::research_export::Input {
            event,
            transaction: &rollback_snapshot_digest(token),
            boot_id,
            action_id: plan.descriptor.action_id.as_str(),
            operation: format!("{:?}", plan.operation),
            process,
            success,
            affected_tasks: matches!(event, super::research_export::Event::Applied)
                .then(|| token.affected_tasks()),
            request: None,
            response: None,
            request_sha256: None,
            response_sha256: None,
            refusal_code: None,
        });
    }

    fn export_refusal(
        &self,
        request: &PrivilegedWorkerRequest,
        response: &PrivilegedWorkerResponse,
    ) {
        let (
            PrivilegedWorkerRequest::ApplyPrepared { plan, .. },
            PrivilegedWorkerResponse::Error { reason_code, .. },
        ) = (request, response)
        else {
            return;
        };
        // These are pre-token validation refusals. Any other error may follow a prepare or mutation and is
        // not evidence of a denial without a write.
        if !super::RESEARCH_PREWRITE_REFUSALS.contains(&reason_code.as_str()) {
            return;
        }
        let (Ok(request_value), Ok(response_value)) = (
            serde_json::to_value(request),
            serde_json::to_value(response),
        ) else {
            return;
        };
        let (Ok(request_bytes), Ok(response_bytes)) = (
            serde_json::to_vec(&request_value),
            serde_json::to_vec(&response_value),
        ) else {
            return;
        };
        let request_sha256 = stutter_core::hash::sha256_hex(&request_bytes);
        let response_sha256 = stutter_core::hash::sha256_hex(&response_bytes);
        let process =
            plan.clone()
                .into_plan_request()
                .ok()
                .and_then(|request| match request.candidate {
                    crate::autotune::planning::candidate::CandidateAction::CpuAffinityProfile {
                        plan,
                    } => plan
                        .tree_starttime_ticks
                        .map(|ticks| (plan.tree_pid, ticks)),
                    crate::autotune::planning::candidate::CandidateAction::CgroupPlacement {
                        plan,
                    } => plan.target_root_pid.zip(plan.target_root_starttime_ticks),
                    _ => None,
                });
        let Ok(boot_id) = stutter_core::boot::current_boot_id() else {
            return;
        };
        let transaction = request_sha256.clone();
        self.export.record(super::research_export::Input {
            event: super::research_export::Event::RequestRefused,
            transaction: &transaction,
            boot_id: &boot_id,
            action_id: plan.descriptor.action_id.as_str(),
            operation: format!("{:?}", plan.operation),
            process,
            success: false,
            affected_tasks: None,
            request: Some(request_value),
            response: Some(response_value),
            request_sha256: Some(request_sha256),
            response_sha256: Some(response_sha256),
            refusal_code: Some(reason_code.clone()),
        });
    }

    /// Worker restart settles every root-issued token before accepting a new connection. The
    /// controller can subsequently repeat its own recovery; completed tokens are idempotent.
    /// A ledger that cannot be read may hold any number of tokens, so it degrades the worker.
    fn outstanding(&self) -> anyhow::Result<Vec<IssuedToken>> {
        let issued = self
            .read()
            .inspect_err(|_| self.recovery_degraded.store(true, Ordering::Release))?;
        Ok(issued
            .into_iter()
            .filter(|issued| !issued.restored)
            .collect())
    }

    pub(super) fn recover_issued(
        &self,
        policy: &crate::daemon_policy::DaemonPolicy,
    ) -> anyhow::Result<()> {
        let outstanding = self.outstanding()?;
        let mut failures = Vec::new();
        for issued in &outstanding {
            let result = (|| {
                self.rollback(RollbackRequest {
                    candidate: issued.plan.clone().into_plan_request()?.candidate,
                    token: issued.token.clone(),
                    policy: policy.clone(),
                    context: Default::default(),
                })?;
                Ok::<(), anyhow::Error>(())
            })();
            if let Err(error) = result {
                let digest = rollback_snapshot_digest(&issued.token);
                failures.push(format!(
                    "token {}: {error:#}",
                    &digest[..digest.len().min(12)]
                ));
            }
        }
        if failures.is_empty() {
            self.recovery_degraded.store(false, Ordering::Release);
            Ok(())
        } else {
            self.recovery_degraded.store(true, Ordering::Release);
            Err(
                anyhow::Error::new(PrivilegedWorkerError::ServiceRollbackUnresolved).context(
                    format!(
                        "{} outstanding worker token(s) remain unresolved: {}",
                        failures.len(),
                        failures.join("; ")
                    ),
                ),
            )
        }
    }

    /// A transaction that stopped before its first mutable write leaves nothing to restore,
    /// whichever boundary caught it: the token is void, and the controller learns by type that the
    /// candidate is stale. Any other outcome passes through untouched.
    fn settle_precommit_abort(
        &self,
        outcome: anyhow::Result<ApplyResult>,
        recorded: Option<&RollbackToken>,
    ) -> anyhow::Result<ApplyResult> {
        let Err(error) = &outcome else {
            return outcome;
        };
        let Some(abort) = crate::actions::precommit::AbortedBeforeMutation::in_chain(error) else {
            return outcome;
        };
        if let Some(token) = recorded {
            self.void_unapplied(token, error)?;
        }
        Err(PrivilegedWorkerError::StaleTargetBeforeMutation {
            detail: format!("{:?}: {abort}", abort.reason),
        }
        .into())
    }

    /// The prepared transaction was abandoned before its first mutable write. The token is retired
    /// as void so no later recovery has anything to restore for it.
    fn void_unapplied(&self, token: &RollbackToken, why: &anyhow::Error) -> anyhow::Result<()> {
        let digest = rollback_snapshot_digest(token);
        let mut tokens = self.read()?;
        if let Some(issued) = tokens
            .iter_mut()
            .find(|issued| rollback_snapshot_digest(&issued.token) == digest && !issued.restored)
        {
            issued.restored = true;
            self.export_event(
                super::research_export::Event::Voided,
                &issued.token,
                &issued.plan,
                &issued.boot_id,
                true,
            );
            crate::audit::append_audit_event_to_path(
                &self.ledger.with_file_name("token-recovery-audit.jsonl"),
                &privileged_operation_audit_event(
                    PrivilegedOperation::RollbackAction,
                    true,
                    format!(
                        "worker-issued token voided digest={digest}: the prepared transaction was abandoned before its first mutable write ({why:#})"
                    ),
                ),
            )?;
            self.write(&tokens)?;
            discard_restore_file(token);
        }
        Ok(())
    }

    fn read(&self) -> anyhow::Result<Vec<IssuedToken>> {
        match fs::read(&self.ledger) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("read worker-issued token ledger"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, tokens: &[IssuedToken]) -> anyhow::Result<()> {
        let parent = self
            .ledger
            .parent()
            .context("worker token ledger needs parent")?;
        fs::create_dir_all(parent)?;
        let tmp = self.ledger.with_extension(format!(
            "tmp-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        serde_json::to_writer(&mut file, tokens)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &self.ledger)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    }

    pub(super) fn record(
        &self,
        token: &RollbackToken,
        plan: &CandidatePlanRequest,
    ) -> anyhow::Result<()> {
        let mut tokens = self.read()?;
        let digest = rollback_snapshot_digest(token);
        if let Some(issued) = tokens
            .iter_mut()
            .find(|issued| rollback_snapshot_digest(&issued.token) == digest)
        {
            anyhow::ensure!(
                issued.restored,
                PrivilegedWorkerError::ServiceTokenAlreadyOutstanding
            );
            // Identical inline restoration data may recur after a completed transaction. It
            // becomes outstanding again before a new commit; an old tombstone cannot skip it.
            issued.restored = false;
            issued.boot_id = stutter_core::boot::current_boot_id()?;
            issued.plan = PrivilegedWorkerCandidatePlan::from_plan_request(plan);
        } else {
            tokens.push(IssuedToken {
                boot_id: stutter_core::boot::current_boot_id()?,
                token: token.clone(),
                plan: PrivilegedWorkerCandidatePlan::from_plan_request(plan),
                restored: false,
            });
        }
        compact_settled(&mut tokens);
        self.write(&tokens)?;
        // Durable before the controller's prepare answer: the export says the transaction was issued.
        self.export_event(
            super::research_export::Event::Prepared,
            token,
            &PrivilegedWorkerCandidatePlan::from_plan_request(plan),
            &stutter_core::boot::current_boot_id()?,
            true,
        );
        Ok(())
    }
}

impl PrivilegedActionService for ServiceActionService {
    fn recovery_degraded(&self) -> bool {
        self.recovery_degraded.load(Ordering::Acquire)
    }

    fn record_research_refusal(
        &self,
        request: &PrivilegedWorkerRequest,
        response: &PrivilegedWorkerResponse,
    ) {
        self.export_refusal(request, response);
    }

    fn fence_status(&self) -> anyhow::Result<FenceReport> {
        let mut report = self.targets.fence_report();
        report.outstanding_tokens = Some(
            self.read()?
                .iter()
                .filter(|issued| !issued.restored)
                .count(),
        );
        Ok(report)
    }
    fn settle_issued_tokens(
        &self,
        policy: &crate::daemon_policy::DaemonPolicy,
    ) -> anyhow::Result<usize> {
        let outstanding = self.outstanding()?.len();
        self.recover_issued(policy)?;
        Ok(outstanding)
    }
    fn dry_run_candidate(
        &self,
        request: CandidateApplyRequest,
    ) -> anyhow::Result<crate::autotune::planning::dry_run::CandidateDryRunRecord> {
        super::service_targets::ServiceTargets::policy(&request.plan.candidate, &request.policy)?;
        self.targets.candidate(&request.plan.candidate)?;
        self.inner.dry_run_candidate(request)
    }
    fn apply_candidate(&self, _: CandidateApplyRequest) -> anyhow::Result<ApplyResult> {
        Err(PrivilegedWorkerError::BoundedServiceRequiresPrepared.into())
    }
    fn apply_candidate_prepared(
        &self,
        request: CandidateApplyRequest,
        prepared: &mut PreparedHook<'_>,
    ) -> anyhow::Result<ApplyResult> {
        let plan = request.plan.clone();
        super::service_targets::ServiceTargets::policy(&plan.candidate, &request.policy)?;
        self.targets.candidate(&plan.candidate)?;
        // One identity for this apply, stamped into what is issued and what is returned.
        let transaction = next_transaction_id();
        let recorded = std::cell::RefCell::new(None::<RollbackToken>);
        let outcome = self.inner.apply_candidate_prepared(request, &mut |token| {
            let token = &token.clone().for_transaction(transaction);
            // Root's token and boot identity are durable before the controller gets a prepare
            // answer and before the first mutable write. A crash retains the authority to restore.
            self.targets.prepared(&plan.candidate, token)?;
            self.record(token, &plan)?;
            *recorded.borrow_mut() = Some(token.clone());
            let barrier =
                prepared(token).and_then(|()| self.targets.prepared(&plan.candidate, token));
            if let Err(error) = &barrier {
                // Nothing was written for this token and nothing will be: it is void, not
                // outstanding, and the audit says so truthfully.
                self.void_unapplied(token, error)?;
            }
            barrier
        });
        let outcome = outcome.map(|mut applied| {
            applied.rollback = applied.rollback.for_transaction(transaction);
            applied
        });
        let result = self.settle_precommit_abort(outcome, recorded.borrow().as_ref());
        if result.is_ok()
            && let (Some(token), Ok(boot)) = (
                recorded.borrow().as_ref(),
                stutter_core::boot::current_boot_id(),
            )
        {
            self.export_event(
                super::research_export::Event::Applied,
                token,
                &PrivilegedWorkerCandidatePlan::from_plan_request(&plan),
                &boot,
                true,
            );
        }
        result
    }
    fn rollback(&self, mut request: RollbackRequest) -> anyhow::Result<RollbackResult> {
        let mut tokens = self.read()?;
        let digest = rollback_snapshot_digest(&request.token);
        let Some(index) = tokens
            .iter()
            .position(|issued| rollback_snapshot_digest(&issued.token) == digest)
        else {
            return Err(PrivilegedWorkerError::ServiceRollbackTokenNotIssued.into());
        };
        let issued = &tokens[index];
        let (exported_plan, exported_boot, exported_token) = (
            issued.plan.clone(),
            issued.boot_id.clone(),
            issued.token.clone(),
        );
        anyhow::ensure!(
            stutter_core::boot::valid_boot_id(&issued.boot_id),
            "malformed worker-issued boot identity"
        );
        if issued.restored {
            return Ok(RollbackResult { affected_tasks: 0 });
        }
        // Resource roots and executors come from the root-issued plan, never the caller.
        request.candidate = issued.plan.clone().into_plan_request()?.candidate;
        // A root-owned snapshot is removed only after a completed physical restore. If the
        // worker died between that unlink and its ledger update, repeating recovery is safe.
        crate::actions::disposition::RollbackDisposition::reset();
        let already_restored = matches!(&issued.token, RollbackToken::CpuAffinityRestoreFile { path, .. } if !path.exists());
        let boot_superseded = issued.boot_id != stutter_core::boot::current_boot_id()?;
        let token_kind = issued.token.clone();
        // Autonomous recovery never infers ownership from missing metadata.
        if !already_restored
            && !boot_superseded
            && let RollbackToken::CgroupRestore { records, .. } = &token_kind
            && records
                .iter()
                .any(|record| record.applied_cgroup.is_none() || record.applied_cgroup_id.is_none())
        {
            crate::audit::append_audit_event_to_path(
                &self.ledger.with_file_name("token-recovery-audit.jsonl"),
                &privileged_operation_audit_event(
                    PrivilegedOperation::RollbackAction,
                    false,
                    format!(
                        "worker-issued token refused digest={digest}: a cgroup record lacks the applied placement identity disposition='{}'",
                        crate::actions::disposition::RollbackDisposition::default()
                    ),
                ),
            )?;
            return Err(PrivilegedWorkerError::ServiceRollbackUnresolved.into());
        }
        let outcome: anyhow::Result<RollbackResult> = if already_restored {
            Ok(RollbackResult { affected_tasks: 0 })
        } else if boot_superseded {
            // Task identities cannot survive reboot; resource tokens enforce their own policy.
            match &token_kind {
                RollbackToken::CpuAffinityRestoreFile { .. }
                | RollbackToken::CgroupRestore { .. }
                | RollbackToken::NiceRestore { .. }
                | RollbackToken::UclampRestore { .. }
                | RollbackToken::IoPrioRestore { .. }
                // A PM QoS lease cannot outlive the boot that held it.
                | RollbackToken::PmQosRelease { .. }
                // resctrl is volatile: its groups vanish at reboot.
                | RollbackToken::ResctrlGroupRemove { .. }
                // kdamond configuration does not survive a reboot.
                | RollbackToken::DamosTeardown { .. }
                // Cgroup directories do not survive a reboot.
                | RollbackToken::CgroupControlRestore { .. }
                // The scheduler choice is volatile: the kernel resets it at boot.
                | RollbackToken::BlockSchedulerRestore { .. }
                // A sched_ext scheduler does not survive a reboot.
                | RollbackToken::ScxSchedulerRestore { .. }
                // Page placement does not survive a reboot.
                | RollbackToken::NumaMigration { .. }
                // Sysctl values are volatile: the kernel resets them at boot.
                | RollbackToken::NetSysctlRestore { .. } => Ok(RollbackResult { affected_tasks: 0 }),
                RollbackToken::CpuPowerRestore { .. }
                | RollbackToken::IrqAffinityRestore { .. }
                | RollbackToken::GpuPowerRestore { .. }
                | RollbackToken::VmKnobRestore { .. }
                | RollbackToken::SysfsRestore { .. } => self.inner.rollback(request),
            }
        } else {
            self.inner.rollback(request)
        };
        // The disposition is collected whether the rollback succeeded or not: the root ledger is
        // the authority on what physically happened, and a refusal is evidence too.
        let disposition = crate::actions::disposition::RollbackDisposition::take();
        let audit = |success: bool, outcome: &str| -> anyhow::Result<()> {
            crate::audit::append_audit_event_to_path(
                &self.ledger.with_file_name("token-recovery-audit.jsonl"),
                &privileged_operation_audit_event(
                    PrivilegedOperation::RollbackAction,
                    success,
                    format!(
                        "worker-issued token {outcome} digest={digest} boot_superseded={boot_superseded} already_restored={already_restored} disposition='{disposition}'"
                    ),
                ),
            )
        };
        match outcome {
            Ok(result) if disposition.unresolved == 0 => {
                audit(true, "settled")?;
                tokens[index].restored = true;
                self.write(&tokens)?;
                discard_restore_file(&token_kind);
                self.export_event(
                    super::research_export::Event::Restored,
                    &exported_token,
                    &exported_plan,
                    &exported_boot,
                    true,
                );
                Ok(result)
            }
            Ok(_) => {
                audit(false, "left unresolved")?;
                self.export_event(
                    super::research_export::Event::RestoreFailed,
                    &exported_token,
                    &exported_plan,
                    &exported_boot,
                    false,
                );
                Err(PrivilegedWorkerError::ServiceRollbackUnresolved.into())
            }
            Err(error) => {
                audit(false, &format!("failed ({error:#})"))?;
                self.export_event(
                    super::research_export::Event::RestoreFailed,
                    &exported_token,
                    &exported_plan,
                    &exported_boot,
                    false,
                );
                if disposition.unresolved > 0 {
                    // The token stays outstanding: a live task is still in Stutter's state.
                    Err(
                        anyhow::Error::new(PrivilegedWorkerError::ServiceRollbackUnresolved)
                            .context(format!("{error:#}")),
                    )
                } else {
                    Err(error)
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "service_tokens_tests.rs"]
mod tests;

#[cfg(test)]
mod audit_tests;
