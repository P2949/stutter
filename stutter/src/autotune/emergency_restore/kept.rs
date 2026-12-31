use std::{collections::BTreeMap, path::Path};

use super::*;
use crate::{
    actions::RollbackToken,
    autotune::{
        history::ControllerPhase,
        kept_ledger::{KeptLedgerEntry, read_kept_ledger, retire_kept},
    },
};

pub(super) struct KeptActionRestoreInput<'a> {
    pub(super) ledger_path: &'a Path,
    pub(super) audit_path: &'a Path,
    pub(super) history_path: &'a Path,
    pub(super) dry_run: bool,
    pub(super) journal_token: Option<&'a RollbackToken>,
    pub(super) journal_restore_succeeded: bool,
}

pub(super) fn restore_kept_action_ledger(
    input: KeptActionRestoreInput<'_>,
) -> anyhow::Result<AutotuneRestoreOutcome> {
    let ledger = read_kept_ledger(input.ledger_path)?;
    let registry = default_autotune_rollback_registry();
    let mut outcome = AutotuneRestoreOutcome {
        status: if input.dry_run {
            AutotuneRestoreStatus::DryRun
        } else {
            AutotuneRestoreStatus::Clean
        },
        restored_actions: 0,
        failed_actions: 0,
        skipped_actions: 0,
        restored_records: 0,
        skipped_missing: 0,
        skipped_identity_mismatch: 0,
        failed_records: 0,
        messages: Vec::new(),
    };
    let mut handled_tokens = BTreeMap::<String, bool>::new();

    for entry in ledger.entries {
        let digest = crate::daemon::privilege::rollback_snapshot_digest(&entry.rollback_token);
        if input.dry_run {
            match registry.preview_token(&entry.rollback_token) {
                Ok(preview) => {
                    outcome.skipped_actions += 1;
                    outcome.messages.push(format!(
                        "kept emergency restore dry-run experiment_id={} action_id={} rollback_kind={} manual_restore_command=\"{}\" {}",
                        entry.experiment_id,
                        entry.action_id,
                        rollback_token_kind(&entry.rollback_token),
                        manual_restore_command_for_token(&entry.rollback_token),
                        preview.message
                    ));
                }
                Err(error) => {
                    outcome.failed_actions += 1;
                    outcome.failed_records += 1;
                    outcome.messages.push(format!(
                        "kept emergency restore preview failed experiment_id={} action_id={}: {error:#}",
                        entry.experiment_id, entry.action_id
                    ));
                }
            }
            continue;
        }

        if let Some(already_restored) = handled_tokens.get(&digest).copied() {
            if already_restored {
                if let Err(error) = retire_kept(input.ledger_path, &entry.experiment_id) {
                    note_kept_failure(
                        &mut outcome,
                        format!(
                            "duplicate kept ledger retirement failed experiment_id={}: {error:#}",
                            entry.experiment_id
                        ),
                    );
                    continue;
                }
                if let Err(error) = audit_kept_resolution(
                    &input,
                    &entry,
                    true,
                    0,
                    "duplicate kept token already restored",
                ) {
                    note_kept_failure(
                        &mut outcome,
                        format!("duplicate kept retirement audit failed: {error:#}"),
                    );
                }
                outcome.messages.push(format!(
                    "retired duplicate kept ledger entry experiment_id={} after token restoration",
                    entry.experiment_id
                ));
            } else {
                outcome.skipped_actions += 1;
                outcome.messages.push(format!(
                    "kept ledger entry experiment_id={} shares an unresolved rollback token and remains pending",
                    entry.experiment_id
                ));
            }
            continue;
        }

        if input.journal_token.is_some_and(|token| {
            crate::daemon::privilege::rollback_snapshot_digest(token) == digest
        }) {
            if input.journal_restore_succeeded {
                if let Err(error) = retire_kept(input.ledger_path, &entry.experiment_id) {
                    note_kept_failure(
                        &mut outcome,
                        format!(
                            "journal-restored kept ledger retirement failed experiment_id={}: {error:#}",
                            entry.experiment_id
                        ),
                    );
                    continue;
                }
                if let Err(error) = audit_kept_resolution(
                    &input,
                    &entry,
                    true,
                    0,
                    "kept token already restored by controller journal",
                ) {
                    note_kept_failure(
                        &mut outcome,
                        format!("journal-restored kept retirement audit failed: {error:#}"),
                    );
                }
                handled_tokens.insert(digest, true);
                outcome.messages.push(format!(
                    "retired kept ledger entry experiment_id={} after matching controller journal restore",
                    entry.experiment_id
                ));
            } else {
                handled_tokens.insert(digest, false);
                outcome.skipped_actions += 1;
                outcome.messages.push(format!(
                    "kept ledger entry experiment_id={} shares the controller journal token; retained for retry after journal restore failure",
                    entry.experiment_id
                ));
            }
            continue;
        }

        if restore_never_proved(&entry) {
            handled_tokens.insert(digest, false);
            note_kept_failure(
                &mut outcome,
                format!(
                    "kept emergency restore refused experiment_id={}: {NEVER_PROVED}",
                    entry.experiment_id
                ),
            );
            continue;
        }

        let summary = match restore_kept_token(&registry, &entry).and_then(|summary| {
            crate::autotune::live_experiment::inherited::none_held(&entry.rollback_token)?;
            Ok(summary)
        }) {
            Ok(summary) => {
                outcome.restored_records += summary.restored_items;
                outcome.skipped_missing += summary.skipped_missing;
                outcome.skipped_identity_mismatch += summary.skipped_identity_mismatch;
                outcome.failed_records += summary.failed_items;
                if summary.failed_items > 0 {
                    outcome.failed_actions += 1;
                    outcome.status = AutotuneRestoreStatus::Faulted;
                    handled_tokens.insert(digest, false);
                    let reason = format!(
                        "kept emergency restore incomplete experiment_id={} action_id={} rollback_kind={} restored_items={} skipped_items={} failed_items={}{}",
                        entry.experiment_id,
                        entry.action_id,
                        summary.rollback_kind,
                        summary.restored_items,
                        summary.skipped_items,
                        summary.failed_items,
                        render_summary_messages(&summary.messages)
                    );
                    if let Err(error) = audit_kept_resolution(
                        &input,
                        &entry,
                        false,
                        summary.restored_items,
                        &reason,
                    ) {
                        note_kept_failure(
                            &mut outcome,
                            format!("kept restore failure audit failed: {error:#}"),
                        );
                    }
                    outcome.messages.push(reason);
                    continue;
                }
                outcome.restored_actions += 1;
                handled_tokens.insert(digest, true);
                summary
            }
            Err(error) => {
                outcome.failed_actions += 1;
                outcome.failed_records += 1;
                outcome.status = AutotuneRestoreStatus::Faulted;
                handled_tokens.insert(digest, false);
                let reason = format!(
                    "kept emergency restore failed experiment_id={} action_id={} rollback_kind={} error={error:#}",
                    entry.experiment_id,
                    entry.action_id,
                    rollback_token_kind(&entry.rollback_token)
                );
                if let Err(audit_error) = audit_kept_resolution(&input, &entry, false, 0, &reason) {
                    note_kept_failure(
                        &mut outcome,
                        format!("kept restore failure audit failed: {audit_error:#}"),
                    );
                }
                outcome.messages.push(reason);
                continue;
            }
        };

        if let Err(error) = retire_kept(input.ledger_path, &entry.experiment_id) {
            outcome.failed_actions += 1;
            outcome.failed_records += 1;
            outcome.status = AutotuneRestoreStatus::Faulted;
            outcome.messages.push(format!(
                "kept token restored but durable ledger retirement failed experiment_id={}: {error:#}",
                entry.experiment_id
            ));
            continue;
        }
        if let Err(error) = audit_kept_resolution(
            &input,
            &entry,
            true,
            summary.restored_items,
            &format!(
                "kept emergency restore succeeded experiment_id={} action_id={} rollback_kind={} restored_items={} skipped_items={}",
                entry.experiment_id,
                entry.action_id,
                summary.rollback_kind,
                summary.restored_items,
                summary.skipped_items
            ),
        ) {
            note_kept_failure(
                &mut outcome,
                format!(
                    "kept restore audit failed experiment_id={}: {error:#}",
                    entry.experiment_id
                ),
            );
        }
        outcome.messages.push(format!(
            "kept emergency restore succeeded experiment_id={} action_id={} rollback_kind={} restored_items={} skipped_items={}",
            entry.experiment_id,
            entry.action_id,
            summary.rollback_kind,
            summary.restored_items,
            summary.skipped_items
        ));
    }

    if outcome.failed_actions > 0 {
        outcome.status = AutotuneRestoreStatus::Faulted;
    } else if input.dry_run && outcome.skipped_actions == 0 {
        outcome.status = AutotuneRestoreStatus::Clean;
    } else if outcome.restored_actions > 0 {
        outcome.status = AutotuneRestoreStatus::Restored;
    }
    Ok(outcome)
}

fn note_kept_failure(outcome: &mut AutotuneRestoreOutcome, message: String) {
    outcome.failed_actions += 1;
    outcome.failed_records += 1;
    outcome.status = AutotuneRestoreStatus::Faulted;
    outcome.messages.push(message);
}

fn audit_kept_resolution(
    input: &KeptActionRestoreInput<'_>,
    entry: &KeptLedgerEntry,
    success: bool,
    affected_tasks: usize,
    message: &str,
) -> anyhow::Result<()> {
    write_emergency_restore_audit_event(
        input.audit_path,
        entry.action_id.as_str(),
        &entry.rollback_token,
        success,
        affected_tasks,
        message.to_owned(),
    )?;
    write_emergency_restore_history_event(EmergencyRestoreHistoryEventInput {
        history_path: input.history_path,
        phase: if success {
            ControllerPhase::Cooldown
        } else {
            ControllerPhase::Faulted
        },
        decision: if success {
            "restored"
        } else {
            "EmergencyRestoreFault"
        },
        experiment_id: entry.experiment_id.as_str(),
        action_id: entry.action_id.as_str(),
        rollback_token: &entry.rollback_token,
        rollback_performed: success,
        reason: message.to_owned(),
    })
}

pub(super) const NEVER_PROVED: &str = "the worker acknowledged this restore and it was never read back as done; \
     it answers a second request without touching anything, so check the tasks and restore them by hand";

/// A single-use token whose restore was acknowledged and not proved, with a task it names still there.
pub(super) fn restore_never_proved(entry: &KeptLedgerEntry) -> bool {
    entry.restore_acknowledged
        && (kept_entry_is_worker_managed(entry)
            || matches!(
                &entry.rollback_token,
                crate::actions::RollbackToken::CpuAffinityRestoreFile { path, .. } if !path.exists()
            ))
        && !crate::autotune::live_experiment::inherited::nothing_holds(
            &entry.rollback_token,
            &crate::autotune::live_experiment::restoration::token_exits(
                Path::new("/proc"),
                &entry.rollback_token,
            ),
        )
}

pub(super) fn kept_entry_is_worker_managed(entry: &KeptLedgerEntry) -> bool {
    // Legacy records do not encode worker_only_mutation, so mode alone cannot prove that the
    // controller issued the token. Ambiguous provenance must be resolved by the worker ledger.
    entry.worker_managed.unwrap_or(true)
}

fn restore_kept_token(
    registry: &crate::actions::RollbackRegistry,
    entry: &KeptLedgerEntry,
) -> anyhow::Result<RollbackRestoreSummary> {
    let worker_managed = kept_entry_is_worker_managed(entry);
    if worker_managed {
        let plan_json = entry
            .worker_plan_json
            .as_deref()
            .context("worker-managed kept token has no persisted rollback plan")?;
        let plan: crate::daemon::privilege::PrivilegedWorkerCandidatePlan =
            serde_json::from_str(plan_json)
                .context("worker-managed kept rollback plan is malformed")?;
        let candidate = plan
            .into_plan_request()
            .context("worker-managed kept rollback plan is invalid")?
            .candidate;
        restore_worker_issued_token(candidate, &entry.rollback_token)
    } else {
        registry.restore_token(&entry.rollback_token).map(|result| {
            rollback_restore_summary_from_registry_result(&entry.rollback_token, result)
        })
    }
}

pub(super) fn combine_restore_outcomes(
    journal: AutotuneRestoreOutcome,
    kept: AutotuneRestoreOutcome,
    dry_run: bool,
) -> AutotuneRestoreOutcome {
    let status = if journal.status == AutotuneRestoreStatus::Faulted
        || kept.status == AutotuneRestoreStatus::Faulted
    {
        AutotuneRestoreStatus::Faulted
    } else if journal.status == AutotuneRestoreStatus::ApplyingWithoutRollbackToken {
        AutotuneRestoreStatus::ApplyingWithoutRollbackToken
    } else if journal.restored_actions + kept.restored_actions > 0 {
        AutotuneRestoreStatus::Restored
    } else if dry_run
        && (journal.status == AutotuneRestoreStatus::DryRun || kept.skipped_actions > 0)
    {
        AutotuneRestoreStatus::DryRun
    } else {
        journal.status
    };
    let mut messages = journal.messages;
    messages.extend(kept.messages);
    AutotuneRestoreOutcome {
        status,
        restored_actions: journal.restored_actions + kept.restored_actions,
        failed_actions: journal.failed_actions + kept.failed_actions,
        skipped_actions: journal.skipped_actions + kept.skipped_actions,
        restored_records: journal.restored_records + kept.restored_records,
        skipped_missing: journal.skipped_missing + kept.skipped_missing,
        skipped_identity_mismatch: journal.skipped_identity_mismatch
            + kept.skipped_identity_mismatch,
        failed_records: journal.failed_records + kept.failed_records,
        messages,
    }
}
