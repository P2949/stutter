//! The controller's cooldowns as the campaign ends (PLAN: the final report states the remaining cooldown). The running
//! controller alone knows them, so they are sealed once into the campaign's directory while it finalizes, and the report
//! reads that file: a later reading never changes what was stated.

use std::fs::File;

use serde::{Deserialize, Serialize};

use crate::autotune::candidate_memory::CandidateMemory;

pub(crate) const FILE: &str = "controller-cooldown.json";

/// Seconds still to run at `captured_unix_seconds`, rounded up; `None` or zero candidates means none was running.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CooldownSnapshot {
    pub captured_unix_seconds: u64,
    /// The controller's own pause after keeping, reverting or faulting.
    pub controller_remaining_seconds: Option<u64>,
    /// The hold placed on reapplication when stored memory could not be read back.
    pub held_remaining_seconds: Option<u64>,
    pub actions_cooling: u64,
    pub longest_action_remaining_seconds: Option<u64>,
    /// Tokens the privileged worker had issued and not restored when asked as the campaign ended (PLAN: zero
    /// outstanding at campaign close); `None` when it could not be asked or did not say, which is not zero.
    pub outstanding_root_tokens: Option<u64>,
}

impl CooldownSnapshot {
    pub(crate) fn of(controller_until: Option<u128>, memory: &CandidateMemory, now: u128) -> Self {
        let remaining = |until: Option<u128>| {
            until
                .and_then(|until| until.checked_sub(now))
                .filter(|left| *left > 0)
                .map(|left| u64::try_from(left.div_ceil(1_000_000_000)).unwrap_or(u64::MAX))
        };
        // One figure per action, from what the gates consult: the latest record of the action, and every workload memory
        // of it (one is stored per context it was measured in, and each holds the action back there). A bar after too
        // many unsuccessful trials is not timed and is not counted.
        let mut actions = std::collections::BTreeMap::new();
        let records = memory.records.iter().filter_map(|record| {
            let latest = memory.last_for_action(&record.action_id)?;
            Some((
                record.action_id.to_string(),
                latest.cooldown_expires_unix_nanos,
            ))
        });
        let workloads = memory.workload_actions.iter().map(|record| {
            (
                record.action_id.to_string(),
                record.cooldown_until_unix_nanos,
            )
        });
        for (action, until) in records.chain(workloads) {
            if let Some(left) = remaining(until) {
                let longest = actions.entry(action).or_insert(0);
                *longest = left.max(*longest);
            }
        }
        Self {
            captured_unix_seconds: u64::try_from(now / 1_000_000_000).unwrap_or(u64::MAX),
            controller_remaining_seconds: remaining(controller_until),
            held_remaining_seconds: remaining(memory.held_until_unix_nanos),
            actions_cooling: actions.len() as u64,
            longest_action_remaining_seconds: actions.values().copied().max(),
            outstanding_root_tokens: None,
        }
    }
}

/// Write once: a resumed finalization keeps what the first one sealed.
pub(crate) fn seal(dir: &File, snapshot: &CooldownSnapshot) -> anyhow::Result<()> {
    match super::report_store::write_new(dir, FILE, &serde_json::to_vec(snapshot)?) {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_none_or(|io| io.kind() != std::io::ErrorKind::AlreadyExists) =>
        {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// The sealed snapshot; `None` when none was sealed or it cannot be read as one, which the report states as unknown.
pub(crate) fn sealed(dir: &File, uid: u32) -> Option<CooldownSnapshot> {
    serde_json::from_slice(&super::report_store::read_private(dir, FILE, uid).ok()?).ok()
}

/// A report's `controller_cooldown` when it is exactly a snapshot, else nothing: unknown, never invented.
pub(crate) fn typed(value: Option<&serde_json::Value>) -> Option<CooldownSnapshot> {
    serde_json::from_value(value?.clone()).ok()
}

#[cfg(test)]
#[path = "cooldown_record_tests.rs"]
mod tests;
