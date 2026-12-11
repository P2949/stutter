//! A group already shown empty and removed is accepted only as that exact generation, gone from its own parent.
use super::*;

impl CommandSession {
    /// Whether the record's removed generation is a finished removal. An absent one is `false`; a present one that cannot be shown
    /// removed (a different group at the name, a missing parent) refuses, and what the record named is carried forward unchanged.
    pub(super) fn accept_removed(&mut self, left: &Left) -> Result<bool, &'static str> {
        let Some(identity) = &left.removed else {
            return Ok(false);
        };
        #[cfg(test)]
        let found = match &self.test_cgroup_parent {
            Some(parent) => LoadCgroup::recover_at(identity, parent),
            None => LoadCgroup::recover(identity),
        };
        #[cfg(not(test))]
        let found = LoadCgroup::recover(identity);
        if !matches!(found, Ok(LoadCgroup::Removed)) {
            return Err("LongSessionTeardownUnproven");
        }
        self.removed = left.removed.clone();
        Ok(true)
    }
}

impl CommandSession {
    /// A record of another boot owes no process or group: none survived it, so nothing it names is
    /// signalled or waited for, and the live session it was bound to is gone with it. Only the ready
    /// paths can still be there.
    pub(super) fn take_over_another_boot(
        &mut self,
        left: Left,
        record: RecoveryRecord,
    ) -> Result<(), &'static str> {
        self.stuck_paths = left
            .stuck_paths
            .into_iter()
            .filter(|path| remains(path))
            .collect();
        self.stuck_paths
            .extend(recover_ready_paths(left.ready, true));
        self.record = Some(record);
        self.persist()
    }

    /// Settle the group a record names through the one durable sequence a live teardown uses, with the complete original
    /// obligations kept in every write: Requested before anything is killed, hierarchically Emptied before the group is removed,
    /// and nothing cleared until the removal is shown. A write that fails stops before the next step. The removed generation is
    /// then remembered while anything else is still owed.
    pub(super) fn settle_recorded_group(
        &mut self,
        left: &Left,
        identity: &CgroupIdentity,
        record: &RecoveryRecord,
    ) -> Result<(), &'static str> {
        const UNPROVEN: &str = "LongSessionTeardownUnproven";
        #[cfg(test)]
        let mut group = match &self.test_cgroup_parent {
            Some(parent) => LoadCgroup::recover_at(identity, parent),
            None => LoadCgroup::recover(identity),
        }
        .map_err(|_| UNPROVEN)?;
        #[cfg(not(test))]
        let mut group = LoadCgroup::recover(identity).map_err(|_| UNPROVEN)?;
        let interim = |group: &LoadCgroup| -> Result<(), &'static str> {
            let Some(identity) = group.identity() else {
                return Ok(());
            };
            let bytes = serde_json::to_vec(&Left {
                cgroup: Some(identity),
                ..left.clone()
            })
            .map_err(|_| UNPROVEN)?;
            record.write(&bytes).map_err(|_| UNPROVEN)
        };
        if !group.begin_settle() {
            return Err(UNPROVEN);
        }
        interim(&group)?;
        if !group.kill_until_empty() {
            return Err(UNPROVEN);
        }
        interim(&group)?;
        if !group.remove() {
            return Err(UNPROVEN);
        }
        self.removed = group.identity().or_else(|| {
            Some(CgroupIdentity {
                phase: SettlePhase::Emptied,
                ..identity.clone()
            })
        });
        Ok(())
    }
}
