//! The prepared-before-mutation transaction of nice: every target is snapshotted with a complete
//! task identity, the token is made durable through the caller's hook, and only then is the first
//! write issued. A target that changed in between aborts the apply with zero writes.
use std::path::Path;

use super::model::{NiceAction, set_task_nice};
use crate::actions::{ApplyResult, NiceRestoreRecord, RollbackToken, TaskRestoreIdentity};

impl NiceAction {
    /// Original-value records for every target whose nice really changes, each bound to the
    /// observed task identity. `require_identity` demands a process id and start time so a
    /// recycled TID can never match.
    pub(super) fn plan_records(
        &self,
        proc_root: &Path,
        require_identity: bool,
    ) -> anyhow::Result<Vec<NiceRestoreRecord>> {
        let mut plan = Vec::new();
        for (snapshot, _) in self.collect_target_snapshots_at(proc_root, &self.policy)? {
            if require_identity {
                anyhow::ensure!(
                    snapshot.starttime_ticks.is_some() && snapshot.process_pid.is_some(),
                    "nice target tid={} lacks a complete task identity",
                    snapshot.tid
                );
            }
            if snapshot.current_nice == self.nice {
                continue;
            }
            let mut record = NiceRestoreRecord::new(
                TaskRestoreIdentity::observed(
                    snapshot.tid,
                    snapshot.process_pid,
                    snapshot.comm.clone(),
                    snapshot.starttime_ticks,
                    snapshot.exe.clone(),
                )
                .with_process_starttime(snapshot.process_starttime_ticks),
                snapshot.current_nice,
            );
            record.applied_nice = Some(self.nice);
            plan.push(record);
        }
        Ok(plan)
    }

    pub(super) fn apply_plan(&self, plan: Vec<NiceRestoreRecord>) -> ApplyResult {
        crate::actions::transaction::ApplyTransaction::new().apply_planned_loop(
            plan,
            |record| {
                set_task_nice(record.tid(), self.nice)
                    .map_err(|e| e.context(format!("failed to set nice for tid={}", record.tid())))
            },
            |records| RollbackToken::NiceRestore { records },
        )
    }

    pub(crate) fn apply_prepared_at(
        &self,
        proc_root: &Path,
        before_mutation: &mut dyn FnMut(&RollbackToken) -> anyhow::Result<()>,
    ) -> ApplyResult {
        // One time for the plan and its re-check, so that they compare equal.
        let at = crate::actions::restore_identity::boot_ticks_now();
        let stamped = |mut plan: Vec<NiceRestoreRecord>| {
            plan.iter_mut()
                .for_each(|record| record.applied_at_ticks = at);
            plan
        };
        let plan = stamped(self.plan_records(proc_root, true)?);
        // The identity-complete original values are durable before the first write.
        before_mutation(&RollbackToken::NiceRestore {
            records: plan.clone(),
        })?;
        // Anything that moved between preparation and commit means the snapshot no longer
        // describes the host; abort with zero writes rather than restore a stale value.
        let tids = plan.iter().map(NiceRestoreRecord::tid).collect::<Vec<_>>();
        crate::actions::precommit::unchanged(
            self.plan_records(proc_root, true).map(stamped),
            &plan,
            "nice target",
            &tids,
            proc_root,
        )?;
        self.apply_plan(plan)
    }
}
