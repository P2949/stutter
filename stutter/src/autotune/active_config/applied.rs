//! Drift checks for an applied action, limited to what its rollback token recorded.

use super::{
    ActiveConfigMatch, ActiveConfigMatchInput,
    helpers::cpu_mask_strings_match,
    task_identity::{RecordedTask, recorded_task},
};
use crate::{
    actions::{AppliedAffinity, RollbackToken},
    autotune::planning::candidate::CandidateAction,
};

impl CandidateAction {
    /// Whether the live state still holds what this action applied.
    ///
    /// Threads that appeared after the action was applied were never changed by
    /// it, so their masks say nothing about external mutation. A recorded thread
    /// that has exited is no longer a target. Tokens that record no per-thread
    /// masks fall back to comparing the candidate with the live state.
    pub fn matches_applied_config(
        &self,
        rollback: &RollbackToken,
        input: ActiveConfigMatchInput<'_>,
    ) -> ActiveConfigMatch {
        let (
            CandidateAction::CpuAffinityProfile { plan },
            RollbackToken::CpuAffinityRestoreFile { path, applied, .. },
        ) = (self, rollback)
        else {
            return self.matches_active_config(input);
        };
        // The token carries what was applied; an older one leaves only the restore file, where it can be read.
        let records = if applied.is_empty() {
            AppliedAffinity::recorded_at(path)
        } else {
            applied.clone()
        };
        if records.is_empty() {
            return self.matches_active_config(input);
        }

        for record in &records {
            let tid = record.tid.as_u32();
            let current = input.snapshot.affinity.per_tid.get(&tid);
            let applied = record.mask.clone();
            // Who holds the id is settled before its mask is read: another thread's mask says nothing either way.
            match recorded_task(
                tid,
                record.process_pid.map(|pid| pid.as_u32()),
                record.process_starttime_ticks,
                record.task_starttime_ticks,
            ) {
                RecordedTask::Gone => continue,
                RecordedTask::Unknown => {
                    return ActiveConfigMatch::Unknown {
                        summary: format!("tid={tid} recorded thread cannot be identified"),
                    };
                }
                RecordedTask::Present => {}
            }
            if current.is_some_and(|current| cpu_mask_strings_match(current, &applied)) {
                continue;
            }
            return match current {
                Some(current) => ActiveConfigMatch::Differs {
                    expected: format!("tid={tid} affinity={applied}"),
                    actual: format!("tid={tid} affinity={current}"),
                },
                None => ActiveConfigMatch::Unknown {
                    summary: format!("tid={tid} applied CPU affinity cannot be read"),
                },
            };
        }

        ActiveConfigMatch::Matches {
            summary: format!(
                "cpu_affinity_profile profile={} recorded threads keep their applied masks",
                plan.profile_name
            ),
        }
    }
}
