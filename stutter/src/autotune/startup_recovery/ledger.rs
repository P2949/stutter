//! Startup recovery of kept actions from the durable kept-action ledger.
use super::{
    RecoverySource, StartupRecoveryConfig, StartupRecoveryOutcome, StartupRecoveryRollbackExecutor,
    recover_applied_journal_record,
};
use crate::autotune::kept_ledger::{kept_ledger_path, read_kept_ledger};

/// Restore each ledger entry. An unreadable ledger is an error: it must never look empty. An entry that fails does not
/// stop the ones after it: every durable token is attempted before the failures are reported together.
pub(super) fn recover_kept_ledger<E: StartupRecoveryRollbackExecutor + ?Sized>(
    config: &StartupRecoveryConfig,
    executor: &mut E,
) -> anyhow::Result<Vec<StartupRecoveryOutcome>> {
    let ledger = read_kept_ledger(&kept_ledger_path(&config.journal_path))?;
    let entries = ledger.entries.len();
    let mut outcomes = Vec::with_capacity(entries);
    let mut failures = Vec::new();
    for entry in ledger.entries {
        let experiment = entry.experiment_id.clone();
        match recover_applied_journal_record(
            config.clone(),
            executor,
            entry.experiment_id,
            entry.action_id,
            entry.rollback_token,
            RecoverySource::Ledger,
            entry.boot_id.as_deref(),
        ) {
            Ok(outcome) => outcomes.push(outcome),
            Err(error) => failures.push(format!("experiment_id={experiment}: {error:#}")),
        }
    }
    anyhow::ensure!(
        failures.is_empty(),
        "kept-action recovery failed for {} of {entries} entries: {}",
        failures.len(),
        failures.join("; ")
    );
    Ok(outcomes)
}

/// Both halves have been attempted by now; report every failure, or the one outcome.
pub(super) fn settle(
    kept: anyhow::Result<Vec<StartupRecoveryOutcome>>,
    journal: anyhow::Result<StartupRecoveryOutcome>,
) -> anyhow::Result<StartupRecoveryOutcome> {
    match (kept, journal) {
        (Ok(kept), Ok(journal)) => Ok(combine(kept, journal)),
        (Err(error), Ok(_)) | (Ok(_), Err(error)) => Err(error),
        (Err(kept), Err(journal)) => Err(kept.context(format!(
            "controller journal recovery also failed: {journal:#}"
        ))),
    }
}

/// One outcome for the caller: a fault anywhere wins, then any recovery, then the journal's own.
fn combine(
    kept: Vec<StartupRecoveryOutcome>,
    journal: StartupRecoveryOutcome,
) -> StartupRecoveryOutcome {
    if journal.is_faulted() {
        return journal;
    }
    if let Some(faulted) = kept.iter().find(|outcome| outcome.is_faulted()) {
        return faulted.clone();
    }
    if journal != StartupRecoveryOutcome::Clean {
        return journal;
    }
    kept.into_iter().next().unwrap_or(journal)
}
