mod applied;
mod collector;
mod helpers;
mod matching;
mod rollback;
mod task_identity;

#[cfg(test)]
mod tests;

pub use collector::{ActiveConfigCollectorInput, collect_active_config};
pub use matching::{ActiveConfigMatch, ActiveConfigMatchInput};
#[cfg(test)]
pub use matching::{candidate_is_noop, candidate_is_noop_with_tasks};
#[cfg(test)]
pub use rollback::verify_rollback_restored_baseline;
pub use rollback::{
    RollbackVerification, verify_applied_affinity, verify_rollback_restored_excluding,
};
