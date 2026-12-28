use std::path::Path;

use anyhow::Context;

use super::fs_io::{resolve_cgroup_fs_path, write_trimmed};
use crate::actions::{
    ActionBoundaryError, CgroupCpusetRestoreRecord, CgroupRestoreRecord, RestoreIdentityStatus,
    RollbackToken,
    disposition::RollbackDisposition,
    restore_write::{RestoreWriteError, classify_restore_write_error},
    rollback::{
        RollbackCandidate, RollbackHandler, RollbackPreview, RollbackResult, token_dry_run_preview,
    },
    verify_task_identity,
};

pub(crate) struct CgroupRollbackHandler {
    /// Startup recovery never restores a record whose task or cgroup identity cannot be verified.
    pub(crate) require_verified_identity: bool,
}

impl RollbackHandler for CgroupRollbackHandler {
    fn id(&self) -> &'static str {
        "cgroup-rollback"
    }

    fn discover(&self) -> anyhow::Result<Vec<RollbackCandidate>> {
        Ok(Vec::new())
    }

    fn dry_run(&self, _: &RollbackCandidate) -> anyhow::Result<RollbackPreview> {
        Err(
            ActionBoundaryError::missing_explicit_rollback_token(self.id(), "cgroup-restore")
                .into(),
        )
    }

    fn restore(&self, _: RollbackCandidate) -> anyhow::Result<RollbackResult> {
        Err(
            ActionBoundaryError::missing_explicit_rollback_token(self.id(), "cgroup-restore")
                .into(),
        )
    }

    fn supports_token(&self, token: &RollbackToken) -> bool {
        token.as_cgroup_restore().is_some()
    }

    fn dry_run_token(&self, token: &RollbackToken) -> anyhow::Result<RollbackPreview> {
        if !self.supports_token(token) {
            return Err(ActionBoundaryError::unsupported_rollback_token(
                self.id(),
                "cgroup-restore",
                token.kind(),
            )
            .into());
        }
        Ok(token_dry_run_preview(self.id(), token, "cgroup-restore"))
    }

    fn restore_token(&self, token: &RollbackToken) -> anyhow::Result<RollbackResult> {
        self.restore_token_at(Path::new("/proc"), Path::new("/sys/fs/cgroup"), token)
    }
}

impl CgroupRollbackHandler {
    pub(super) fn restore_token_at(
        &self,
        proc_root: &Path,
        cgroup_root: &Path,
        token: &RollbackToken,
    ) -> anyhow::Result<RollbackResult> {
        let Some((records, cpuset)) = token.as_cgroup_restore() else {
            return Err(ActionBoundaryError::unsupported_rollback_token(
                self.id(),
                "cgroup-restore",
                token.kind(),
            )
            .into());
        };

        let mut restored = 0;
        let mut skipped_dead = 0;
        let mut skipped_identity_mismatch = 0;
        let mut skipped_externally_changed = 0;
        let mut legacy_unverified = 0;
        let mut errors = 0;
        let mut messages = Vec::new();
        let mut restored_processes = std::collections::BTreeSet::new();

        for record in records {
            let identity = record.restore_identity();
            let tid = identity.tid.as_u32();
            let status = verify_task_identity(proc_root, &identity);
            match status {
                RestoreIdentityStatus::Missing => {
                    skipped_dead += 1;
                    RollbackDisposition::record(|d| d.target_gone += 1);
                    log::debug!("cgroup restore skipped: task tid={} is missing/dead", tid);
                    continue;
                }
                RestoreIdentityStatus::Mismatch { reason } => {
                    skipped_identity_mismatch += 1;
                    RollbackDisposition::record(|d| d.identity_superseded += 1);
                    let msg = format!(
                        "cgroup restore identity mismatch for tid={}: {}",
                        tid, reason
                    );
                    log::warn!("{}", msg);
                    messages.push(msg);
                    continue;
                }
                RestoreIdentityStatus::UnknownLegacy if self.require_verified_identity => {
                    skipped_identity_mismatch += 1;
                    messages.push(format!(
                        "cgroup restore refused unverifiable task identity for tid={tid}"
                    ));
                    continue;
                }
                RestoreIdentityStatus::UnknownLegacy => {
                    legacy_unverified += 1;
                    log::warn!(
                        "cgroup restore running in legacy mode (unverified identity) for tid={}",
                        tid
                    );
                }
                RestoreIdentityStatus::SameTask => {}
            }

            match super::ownership::applied_ownership(proc_root, cgroup_root, record, tid) {
                super::ownership::Ownership::Owned => {}
                super::ownership::Ownership::Superseded(why) => {
                    skipped_externally_changed += 1;
                    RollbackDisposition::record(|d| d.superseded_externally += 1);
                    let msg = format!("cgroup restore preserved an external placement: {why}");
                    log::warn!("{msg}");
                    messages.push(msg);
                    continue;
                }
                super::ownership::Ownership::Gone => {
                    skipped_dead += 1;
                    RollbackDisposition::record(|d| d.target_gone += 1);
                    continue;
                }
                super::ownership::Ownership::Unknown(why) => {
                    errors += 1;
                    RollbackDisposition::record(|d| d.unresolved += 1);
                    let msg =
                        format!("cgroup restore cannot establish ownership of tid={tid}: {why}");
                    log::error!("{msg}");
                    messages.push(msg);
                    continue;
                }
            }

            let original_cgroup = match resolve_cgroup_fs_path(cgroup_root, &record.original_cgroup)
            {
                Ok(path) => path,
                Err(error) => {
                    // Still in stutter's placement with nowhere safe to go back to: unresolved.
                    errors += 1;
                    RollbackDisposition::record(|d| d.unresolved += 1);
                    messages.push(format!(
                        "failed to resolve original cgroup path {}: {error:#}",
                        record.original_cgroup.display()
                    ));
                    continue;
                }
            };
            let expected_id = record.original_cgroup_id;
            let current_id = super::prepared::cgroup_id(&original_cgroup).ok();
            if (self.require_verified_identity && expected_id.is_none())
                || expected_id.is_some_and(|expected| current_id != Some(expected))
            {
                // The task is alive and still where Stutter put it, so refusing to write leaves
                // Stutter's own mutation in place: that is unresolved, not restored.
                errors += 1;
                RollbackDisposition::record(|d| d.unresolved += 1);
                messages.push(format!(
                    "cgroup restore refused: original cgroup {} is not the cgroup tid={tid} left, and the task is still in stutter's placement",
                    record.original_cgroup.display()
                ));
                continue;
            }
            let cgroup_procs = original_cgroup.join("cgroup.procs");
            let process = identity.process_pid.map_or(tid, |pid| pid.as_u32());
            if restored_processes.contains(&(process, record.original_cgroup.clone())) {
                // `cgroup.procs` is process-granular: the whole thread group already went back.
                restored += 1;
                continue;
            }
            match write_trimmed(&cgroup_procs, &tid.to_string()) {
                Ok(()) => {
                    restored_processes.insert((process, record.original_cgroup.clone()));
                    restored += 1;
                    RollbackDisposition::record(|d| d.restored += 1);
                }
                Err(e) => match classify_restore_write_error(proc_root, tid, e) {
                    RestoreWriteError::MissingTask => {
                        skipped_dead += 1;
                        log::debug!("cgroup restore skipped: task tid={} is missing/dead", tid);
                    }
                    RestoreWriteError::PermissionDenied(e)
                    | RestoreWriteError::InvalidValue(e)
                    | RestoreWriteError::Io(e) => {
                        RollbackDisposition::record(|d| d.unresolved += 1);
                        errors += 1;
                        let msg = format!(
                            "failed to restore pid={} to cgroup {}: {}",
                            tid,
                            original_cgroup.display(),
                            e
                        );
                        log::error!("{}", msg);
                        messages.push(msg);
                    }
                },
            }
        }

        if let Some(cpuset) = cpuset {
            match restore_cpuset_record(cgroup_root, cpuset) {
                Ok(restored_files) => {
                    restored += restored_files;
                }
                Err(err) => {
                    errors += 1;
                    let msg = format!("failed to restore cgroup cpuset state: {err:#}");
                    log::error!("{}", msg);
                    messages.push(msg);
                }
            }
        }

        if errors > 0 {
            return Err(ActionBoundaryError::restore_failed(
                "cgroup",
                format!(
                    "failed to rollback cgroup placement: {}",
                    messages.join("; ")
                ),
            )
            .into());
        }

        Ok(RollbackResult {
            handler_id: self.id(),
            restore_path: token.restore_path().cloned().unwrap_or_default(),
            restored,
            skipped_dead,
            skipped_identity_mismatch,
            skipped_externally_changed,
            legacy_unverified,
            errors,
            messages,
        })
    }
}

pub(super) fn cgroup_partial_token(
    records: Vec<CgroupRestoreRecord>,
    cpuset_changed: bool,
    cpuset: &Option<CgroupCpusetRestoreRecord>,
) -> Option<RollbackToken> {
    if records.is_empty() && !cpuset_changed {
        None
    } else {
        Some(RollbackToken::CgroupRestore {
            records,
            cpuset: if cpuset_changed { cpuset.clone() } else { None },
            transaction: None,
        })
    }
}

pub(super) fn restore_cpuset_record(
    cgroup_root: &Path,
    record: &CgroupCpusetRestoreRecord,
) -> anyhow::Result<usize> {
    let cgroup_path =
        resolve_cgroup_fs_path(cgroup_root, &record.cgroup_path).with_context(|| {
            format!(
                "failed to resolve cgroup cpuset restore path {}",
                record.cgroup_path.display()
            )
        })?;

    let mut restored = 0usize;
    if let Some(original) = &record.original_cpuset_cpus {
        write_trimmed(&cgroup_path.join("cpuset.cpus"), original).with_context(|| {
            format!(
                "failed to restore {}",
                cgroup_path.join("cpuset.cpus").display()
            )
        })?;
        restored += 1;
    }

    if let Some(original) = &record.original_cpuset_mems {
        write_trimmed(&cgroup_path.join("cpuset.mems"), original).with_context(|| {
            format!(
                "failed to restore {}",
                cgroup_path.join("cpuset.mems").display()
            )
        })?;
        restored += 1;
    }

    Ok(restored)
}

#[cfg(test)]
use std::io;

#[cfg(test)]
pub(super) fn is_dead_task_io_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|io_err| {
            io_err.kind() == io::ErrorKind::NotFound || io_err.raw_os_error() == Some(libc::ESRCH)
        })
    })
}
