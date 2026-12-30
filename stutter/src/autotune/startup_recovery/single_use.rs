//! Recovery of a rollback that was acknowledged and never proved.

use super::StartupRecoveryConfig;
use crate::actions::RollbackToken;

/// For a worker-issued token whose restore was acknowledged and never proved: whether every task it names has exited.
/// `None` for any other token, which recovery may send.
pub(super) fn unproved_single_use(
    config: &StartupRecoveryConfig,
    token: &RollbackToken,
) -> anyhow::Result<Option<bool>> {
    let ledger = crate::autotune::kept_ledger::read_kept_ledger(
        &crate::autotune::kept_ledger::kept_ledger_path(&config.journal_path),
    )?;
    Ok(ledger
        .entries
        .iter()
        .any(|entry| {
            entry.rollback_token == *token
                && entry.restore_acknowledged
                && entry.worker_managed == Some(true)
        })
        .then(|| {
            crate::autotune::live_experiment::restoration::token_exits(
                std::path::Path::new("/proc"),
                token,
            )
            .all
        }))
}
