//! Drift checks for an applied action, limited to what its rollback token recorded.

use super::{
    ActiveConfigMatch, ActiveConfigMatchInput, helpers::cpu_mask_strings_match,
    matching::recorded_task_is_gone,
};
use crate::{actions::RollbackToken, autotune::planning::candidate::CandidateAction};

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
            RollbackToken::CpuAffinityRestoreFile { path, .. },
        ) = (self, rollback)
        else {
            return self.matches_active_config(input);
        };
        let Some(state) = crate::profile_restore::load_restore_state(path)
            .ok()
            .filter(|state| !state.affinity_records.is_empty())
        else {
            return self.matches_active_config(input);
        };

        for record in &state.affinity_records {
            let tid = record.tid.as_u32();
            let current = input.snapshot.affinity.per_tid.get(&tid);
            let applied = record.applied_mask.to_range_string();
            if current.is_some_and(|current| cpu_mask_strings_match(current, &applied))
                || recorded_task_is_gone(
                    tid,
                    record.process_pid.map(|pid| pid.as_u32()),
                    record.process_starttime_ticks,
                )
            {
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
