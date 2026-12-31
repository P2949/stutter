//! What a startup rollback reports. A result that names errors restored less than all: its entry stays.

use super::{StartupRecoveryRollbackSummary, *};

pub(super) fn summary_from_rollback_result(
    token: &RollbackToken,
    result: crate::actions::RollbackResult,
) -> StartupRecoveryRollbackSummary {
    let skipped_items =
        result.skipped_dead + result.skipped_identity_mismatch + result.legacy_unverified;
    let mut message = format!(
        "rollback_kind={} restored_items={} skipped_items={}",
        rollback_token_kind(token),
        result.restored,
        skipped_items
    );
    if result.errors > 0 {
        message.push_str(&format!(" errors={}", result.errors));
    }
    if !result.messages.is_empty() {
        message.push_str(" messages=\"");
        message.push_str(&result.messages.join("; "));
        message.push('"');
    }

    StartupRecoveryRollbackSummary {
        affected_tasks: result.restored,
        message,
    }
}
