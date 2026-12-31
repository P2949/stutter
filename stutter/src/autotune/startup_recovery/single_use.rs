//! Recovery of a rollback that was acknowledged and never proved.

use super::StartupRecoveryConfig;
use crate::actions::RollbackToken;

/// For a token whose restore was acknowledged, never proved and cannot be sent again: whether every task it names has
/// exited. That is a worker-issued token, or an affinity token whose restore file is gone, so that sending it would
/// restore nothing. `None` for any other token, which recovery may send.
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
                && (entry.worker_managed == Some(true)
                    || matches!(
                        token,
                        RollbackToken::CpuAffinityRestoreFile { path, .. } if !path.exists()
                    ))
        })
        .then(|| {
            let exits = crate::autotune::live_experiment::restoration::token_exits(
                std::path::Path::new("/proc"),
                token,
            );
            crate::autotune::live_experiment::inherited::nothing_holds(token, &exits)
        }))
}
