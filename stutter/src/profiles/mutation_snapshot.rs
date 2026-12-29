//! The process scan behind a profile mutation, its dry run and its readback.

use std::time::Duration;

use crate::process_tree::{self, TargetSnapshot, TargetSnapshotInput};

/// The default scan budget is sized for a periodic tick. A mutation happens once and must see the
/// whole tree, so it waits much longer and refuses a scan that still did not finish.
const MUTATION_SCAN_LIMIT: Duration = Duration::from_secs(2);

pub(super) fn for_mutation(tree_pid: u32) -> anyhow::Result<TargetSnapshot> {
    complete(tree_pid, MUTATION_SCAN_LIMIT)
}

fn complete(tree_pid: u32, limit: Duration) -> anyhow::Result<TargetSnapshot> {
    let snapshot = process_tree::target_snapshot(
        TargetSnapshotInput::default()
            .tree_pids(&[tree_pid])
            .max_scan_duration(limit),
    );
    anyhow::ensure!(
        !snapshot.budget_report.scan_timed_out,
        "process scan ran out of time; nothing was changed"
    );
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_truncated_scan_is_refused_rather_than_applied_to_part_of_a_tree() {
        let error = complete(std::process::id(), Duration::ZERO)
            .unwrap_err()
            .to_string();
        assert!(error.contains("ran out of time"), "{error}");
        assert!(!for_mutation(std::process::id()).unwrap().tasks.is_empty());
    }
}
