//! Cgroup placement action.
//!
//! Owns audited task migration into configured cgroups and cpuset restoration.
//! Helper modules separate validation, procfs identity checks, filesystem I/O,
//! and rollback handling so mutation sequencing remains reviewable.

use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::actions::{
    ActionBoundaryError, ActionId, ActionState, ActionWarning, ApplyResult,
    CgroupCpusetRestoreRecord, CgroupRestoreRecord, PartialApplyError, RestoreIdentityStatus,
    RollbackToken, SafetyClass, TaskRestoreIdentity, TuningAction,
    disposition::RollbackDisposition,
    restore_write::{RestoreSummary, RestoreWriteError, classify_restore_write_error},
    verify_task_identity,
};

mod acceptance;
pub(crate) mod control;
pub(crate) mod control_action;
pub(crate) mod control_rollback;
pub(crate) mod control_transaction;
mod fs_io;
mod model;
mod ownership;
mod prepared;
mod procfs;
mod rollback;
mod validation;

#[cfg(test)]
mod tests;

pub use acceptance::verify_cgroup_lifecycle;
pub(crate) use fs_io::resolve_cgroup_fs_path as cgroup_fs_path;
use fs_io::*;
use model::CgroupTargetSnapshot;
pub use model::{CgroupPlacementAction, CgroupPlacementPolicy, CgroupPlacementTarget};
pub(crate) use prepared::cgroup_id;
use procfs::*;
pub(crate) use rollback::CgroupRollbackHandler;
use rollback::*;
use validation::*;
impl CgroupPlacementAction {
    pub fn preflight_with_policy(
        &self,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<Vec<ActionWarning>> {
        self.preflight_at(Path::new("/proc"), policy)
    }

    #[cfg(test)]
    pub(crate) fn preflight_with_policy_at_for_tests(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<Vec<ActionWarning>> {
        self.preflight_at(proc_root, policy)
    }

    fn preflight_at(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<Vec<ActionWarning>> {
        self.collect_target_snapshots_at(proc_root, policy)
            .map(|snapshots| {
                snapshots
                    .into_iter()
                    .flat_map(|(_, warnings)| warnings)
                    .collect()
            })
    }

    fn dry_run_at(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<ActionState> {
        let snapshots = self.collect_target_snapshots_at(proc_root, policy)?;
        let target_abs = self.target_cgroup_abs()?;
        let mut warnings = Vec::new();
        let mut pending_changes = 0usize;

        for (snapshot, target_warnings) in snapshots {
            warnings.extend(target_warnings);
            if self
                .cgroup_root
                .join(strip_cgroup_leading_slash(&snapshot.original_cgroup))
                != target_abs
            {
                pending_changes += 1;
            }
        }

        if self.cpuset_cpus.is_some() || self.cpuset_mems.is_some() {
            pending_changes = pending_changes.saturating_add(1);
        }

        Ok(ActionState {
            applied: false,
            affected_tasks: pending_changes,
            checked_tasks: self.targets.len(),
            pending_changes,
            warnings,
        })
    }

    fn verify_at(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<ActionState> {
        validate_action_request(self, policy)?;
        let target_rel = normalize_cgroup_path(&self.target_cgroup)?;
        let target_abs = self.target_cgroup_abs()?;
        let mut warnings = Vec::new();
        let mut checked_tasks = 0usize;
        let mut pending_changes = 0usize;

        for target in &self.targets {
            if !task_exists(proc_root, target.identity.tid.as_u32()) {
                warnings.push(ActionWarning {
                    message: format!(
                        "target tid={} exited before cgroup placement verify completed",
                        target.identity.tid
                    ),
                });
                continue;
            }

            checked_tasks += 1;
            let current = read_proc_cgroup_path_at(proc_root, target.identity.tid.as_u32())
                .with_context(|| {
                    format!(
                        "failed to read current cgroup for tid={}",
                        target.identity.tid
                    )
                })?;

            if normalize_cgroup_path(&current)? != target_rel {
                pending_changes += 1;
            }
        }

        if self.cpuset_cpus.is_some() {
            let current = read_trimmed(&target_abs.join("cpuset.cpus")).with_context(|| {
                format!(
                    "failed to read {}",
                    target_abs.join("cpuset.cpus").display()
                )
            })?;
            if Some(current.as_str()) != self.cpuset_cpus.as_deref() {
                pending_changes += 1;
            }
        }

        if self.cpuset_mems.is_some() {
            let current = read_trimmed(&target_abs.join("cpuset.mems")).with_context(|| {
                format!(
                    "failed to read {}",
                    target_abs.join("cpuset.mems").display()
                )
            })?;
            if Some(current.as_str()) != self.cpuset_mems.as_deref() {
                pending_changes += 1;
            }
        }

        Ok(ActionState {
            applied: checked_tasks > 0 && pending_changes == 0,
            affected_tasks: checked_tasks,
            checked_tasks,
            pending_changes,
            warnings,
        })
    }

    fn collect_target_snapshots_at(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
    ) -> anyhow::Result<Vec<(CgroupTargetSnapshot, Vec<ActionWarning>)>> {
        validate_action_request(self, policy)?;
        preflight_cgroup_files(self, policy)?;

        let mut snapshots = Vec::with_capacity(self.targets.len());

        for target in &self.targets {
            validate_target_class(target.class)?;
            let snapshot =
                read_target_snapshot_at(proc_root, &target.identity).with_context(|| {
                    format!(
                        "failed to preflight cgroup target tid={}",
                        target.identity.tid
                    )
                })?;
            refuse_cpu_widening(self, proc_root, snapshot.tid)?;
            let warnings = identity_warnings(&target.identity, &snapshot);
            snapshots.push((snapshot, warnings));
        }

        Ok(snapshots)
    }

    fn cpuset_restore_record(
        &self,
        target_abs: &Path,
    ) -> anyhow::Result<Option<CgroupCpusetRestoreRecord>> {
        if self.cpuset_cpus.is_none() && self.cpuset_mems.is_none() {
            return Ok(None);
        }

        Ok(Some(CgroupCpusetRestoreRecord {
            cgroup_path: normalize_cgroup_path(&self.target_cgroup)?,
            original_cpuset_cpus: if self.cpuset_cpus.is_some() {
                read_optional_trimmed(&target_abs.join("cpuset.cpus"))?
            } else {
                None
            },
            original_cpuset_mems: if self.cpuset_mems.is_some() {
                read_optional_trimmed(&target_abs.join("cpuset.mems"))?
            } else {
                None
            },
        }))
    }

    fn target_cgroup_abs(&self) -> anyhow::Result<PathBuf> {
        let target_rel = normalize_cgroup_path(&self.target_cgroup)?;
        Ok(self
            .cgroup_root
            .join(strip_cgroup_leading_slash(&target_rel)))
    }

    pub(crate) fn rollback_at(
        &self,
        proc_root: &Path,
        token: &RollbackToken,
    ) -> anyhow::Result<()> {
        let Some((records, cpuset)) = token.as_cgroup_restore() else {
            return Err(crate::actions::ActionError::invalid_rollback_token_kind(
                token.kind_error("cgroup-restore"),
            )
            .into());
        };

        let mut failures = Vec::new();
        let mut summary = RestoreSummary::default();
        let mut restored_processes = std::collections::BTreeSet::new();

        for record in records {
            let identity = record.restore_identity();
            let tid = identity.tid.as_u32();
            match verify_task_identity(proc_root, &identity) {
                RestoreIdentityStatus::SameTask => {}
                RestoreIdentityStatus::UnknownLegacy => {
                    log::warn!(
                        "cgroup rollback running in legacy mode (unverified identity) for tid={}",
                        tid
                    );
                }
                RestoreIdentityStatus::Missing => {
                    summary.record_missing();
                    RollbackDisposition::record(|d| d.target_gone += 1);
                    log::info!(
                        "cgroup_rollback_skip_exited_task tid={} original_cgroup={}",
                        tid,
                        record.original_cgroup.display()
                    );
                    continue;
                }
                RestoreIdentityStatus::Mismatch { reason } => {
                    summary.record_identity_mismatch();
                    RollbackDisposition::record(|d| d.identity_superseded += 1);
                    log::warn!(
                        "cgroup_rollback_skip_identity_mismatch tid={} original_cgroup={} reason={}",
                        tid,
                        record.original_cgroup.display(),
                        reason
                    );
                    continue;
                }
            }

            match ownership::applied_ownership(proc_root, &self.cgroup_root, record, tid) {
                ownership::Ownership::Owned => {}
                ownership::Ownership::Superseded(why) => {
                    summary.record_externally_changed();
                    RollbackDisposition::record(|d| d.superseded_externally += 1);
                    log::warn!("cgroup_rollback_preserved_external_placement {why}");
                    continue;
                }
                ownership::Ownership::Gone => {
                    summary.record_missing();
                    RollbackDisposition::record(|d| d.target_gone += 1);
                    continue;
                }
                ownership::Ownership::Unknown(why) => {
                    summary.record_failure();
                    RollbackDisposition::record(|d| d.unresolved += 1);
                    failures.push(format!(
                        "tid={tid} ownership could not be established: {why}"
                    ));
                    continue;
                }
            }

            let original_abs = match cgroup_fs_path(&self.cgroup_root, &record.original_cgroup) {
                Ok(path) => path,
                Err(error) => {
                    summary.record_failure();
                    RollbackDisposition::record(|d| d.unresolved += 1);
                    failures.push(format!(
                        "tid={tid} failed to resolve original cgroup path {}: {error:#}",
                        record.original_cgroup.display()
                    ));
                    continue;
                }
            };
            if let Some(expected) = record.original_cgroup_id
                && cgroup_id(&original_abs).ok() != Some(expected)
            {
                // Alive and still where Stutter put it: refusing leaves its mutation in place.
                summary.record_failure();
                RollbackDisposition::record(|d| d.unresolved += 1);
                failures.push(format!(
                    "tid={tid} original_cgroup={} is not the cgroup the task left and the task is still in stutter's placement",
                    record.original_cgroup.display()
                ));
                continue;
            }
            let procs = original_abs.join("cgroup.procs");
            let process = identity.process_pid.map_or(tid, |pid| pid.as_u32());
            if restored_processes.contains(&(process, record.original_cgroup.clone())) {
                // The process (every thread) already went back with an earlier record.
                summary.record_restored();
                continue;
            }

            if let Err(err) = write_trimmed(&procs, &tid.to_string()) {
                match classify_restore_write_error(proc_root, tid, err) {
                    RestoreWriteError::MissingTask => {
                        summary.record_missing();
                        log::info!(
                            "cgroup_rollback_skip_exited_task tid={} original_cgroup={}",
                            tid,
                            record.original_cgroup.display()
                        );
                    }
                    RestoreWriteError::PermissionDenied(err)
                    | RestoreWriteError::InvalidValue(err)
                    | RestoreWriteError::Io(err) => {
                        RollbackDisposition::record(|d| d.unresolved += 1);
                        summary.record_failure();
                        failures.push(format!(
                            "tid={} original_cgroup={} error={err:#}",
                            tid,
                            original_abs.display()
                        ));
                    }
                }
            } else {
                restored_processes.insert((process, record.original_cgroup.clone()));
                summary.record_restored();
                RollbackDisposition::record(|d| d.restored += 1);
            }
        }

        if let Some(cpuset) = cpuset
            && let Err(err) = restore_cpuset_record(&self.cgroup_root, cpuset)
        {
            summary.record_failure();
            failures.push(format!("cpuset_restore_error={err:#}"));
        }

        if summary.has_failures() {
            return Err(ActionBoundaryError::restore_failed(
                "cgroup",
                format!(
                    "failed to rollback cgroup placement after attempting all records: restored={} skipped_missing={} skipped_identity_mismatch={} failed={} errors={}",
                    summary.restored,
                    summary.skipped_missing,
                    summary.skipped_identity_mismatch,
                    summary.failed,
                    failures.join("; ")
                ),
            )
            .into());
        }

        Ok(())
    }

    fn apply_at(&self, proc_root: &Path, policy: &CgroupPlacementPolicy) -> ApplyResult {
        let mut writer = FsCgroupFileWriter;
        self.apply_at_with_writer(proc_root, policy, &mut writer)
    }

    fn apply_at_with_writer<W: CgroupFileWriter>(
        &self,
        proc_root: &Path,
        policy: &CgroupPlacementPolicy,
        writer: &mut W,
    ) -> ApplyResult {
        let snapshots = self.collect_target_snapshots_at(proc_root, policy)?;
        let target_abs = self.target_cgroup_abs()?;
        let cpuset = self.cpuset_restore_record(&target_abs)?;
        let mut cpuset_changed = false;

        if let Some(cpuset_cpus) = &self.cpuset_cpus {
            writer
                .write_trimmed(&target_abs.join("cpuset.cpus"), cpuset_cpus)
                .with_context(|| {
                    format!(
                        "failed to write {}",
                        target_abs.join("cpuset.cpus").display()
                    )
                })?;
            cpuset_changed = true;
        }

        if let Some(cpuset_mems) = &self.cpuset_mems
            && let Err(err) = writer
                .write_trimmed(&target_abs.join("cpuset.mems"), cpuset_mems)
                .with_context(|| {
                    format!(
                        "failed to write {}",
                        target_abs.join("cpuset.mems").display()
                    )
                })
        {
            return Err(self.partial_apply_error(err, Vec::new(), cpuset_changed, &cpuset));
        }
        if self.cpuset_mems.is_some() {
            cpuset_changed = true;
        }

        let mut records = Vec::new();
        for (snapshot, _) in snapshots {
            let current_target = self
                .cgroup_root
                .join(strip_cgroup_leading_slash(&snapshot.original_cgroup));
            if current_target == target_abs {
                continue;
            }

            let mut identity = TaskRestoreIdentity::observed(
                snapshot.tid,
                snapshot.process_pid,
                snapshot.comm.clone(),
                snapshot.starttime_ticks,
                snapshot.exe.clone(),
            );
            identity.process_starttime_ticks = snapshot.process_starttime_ticks;

            if let Err(err) = writer
                .write_trimmed(&target_abs.join("cgroup.procs"), &snapshot.tid.to_string())
                .with_context(|| {
                    format!(
                        "failed to move tid={} to {}",
                        snapshot.tid,
                        target_abs.display()
                    )
                })
            {
                return Err(self.partial_apply_error(err, records, cpuset_changed, &cpuset));
            }

            records.push(CgroupRestoreRecord::new(identity, snapshot.original_cgroup));
        }

        Ok(RollbackToken::CgroupRestore {
            records,
            cpuset: cpuset.filter(|_| cpuset_changed),
            transaction: None,
        })
    }

    fn partial_apply_error(
        &self,
        source: anyhow::Error,
        records: Vec<CgroupRestoreRecord>,
        cpuset_changed: bool,
        cpuset: &Option<CgroupCpusetRestoreRecord>,
    ) -> PartialApplyError {
        PartialApplyError {
            source,
            rollback: cgroup_partial_token(records, cpuset_changed, cpuset),
        }
    }
}

impl TuningAction for CgroupPlacementAction {
    fn id(&self) -> ActionId {
        ActionId::new(format!(
            "cgroup:place:{}:targets:{}",
            normalize_cgroup_path(&self.target_cgroup)
                .map(|path| path.display().to_string())
                .unwrap_or_else(|_| self.target_cgroup.display().to_string()),
            self.targets.len()
        ))
    }

    fn describe(&self) -> String {
        let tids = self
            .targets
            .iter()
            .map(|target| target.identity.tid.to_string())
            .collect::<Vec<_>>()
            .join(",");
        format!(
            "move task(s) [{}] to cgroup {}",
            tids,
            self.target_cgroup.display()
        )
    }

    fn safety_class(&self) -> SafetyClass {
        SafetyClass::ReversibleMediumRisk
    }

    fn preflight(&self) -> anyhow::Result<Vec<ActionWarning>> {
        self.preflight_with_policy(&CgroupPlacementPolicy::default())
    }

    fn dry_run(&self) -> anyhow::Result<ActionState> {
        self.dry_run_at(Path::new("/proc"), &CgroupPlacementPolicy::default())
    }

    fn apply(&self) -> ApplyResult {
        self.apply_at(Path::new("/proc"), &CgroupPlacementPolicy::default())
    }

    fn prepared_before_mutation(&self) -> bool {
        true
    }

    fn apply_with_prepared_rollback(
        &self,
        before_mutation: &mut dyn FnMut(&RollbackToken) -> anyhow::Result<()>,
    ) -> ApplyResult {
        self.apply_prepared_at(
            Path::new("/proc"),
            &CgroupPlacementPolicy::default(),
            before_mutation,
        )
    }

    fn verify(&self) -> anyhow::Result<ActionState> {
        self.verify_at(Path::new("/proc"), &CgroupPlacementPolicy::default())
    }

    fn rollback(&self, token: &RollbackToken) -> anyhow::Result<()> {
        self.rollback_at(Path::new("/proc"), token)
    }
}
