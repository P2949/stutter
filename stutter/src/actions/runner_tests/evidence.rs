use super::{
    ActionRunPolicy, ActionSource, apply_policy, run_audited_action_with_audit_path, temp_dir,
};
use crate::{
    actions::{ActionState, fake_action::FakeAction},
    daemon_policy::ActionEffectScope,
};

fn state(
    applied: bool,
    affected_tasks: usize,
    checked_tasks: usize,
    pending_changes: usize,
) -> ActionState {
    ActionState {
        applied,
        affected_tasks,
        checked_tasks,
        pending_changes,
        warnings: Vec::new(),
    }
}

#[test]
fn task_scoped_readback_must_prove_effect_population_and_no_pending_changes() {
    for (name, readback) in [
        ("not-applied", state(false, 1, 1, 0)),
        ("pending", state(true, 1, 1, 1)),
        ("zero-population", state(true, 0, 0, 0)),
    ] {
        let directory = temp_dir(name);
        let action = FakeAction::new().with_verify_state(readback);
        let result = run_audited_action_with_audit_path(
            "readback-evidence",
            &action,
            apply_policy(),
            &directory.join("audit.jsonl"),
        );
        assert!(result.is_err(), "{name} readback was accepted");
        assert!(
            action.rolled_back(),
            "{name} readback did not trigger rollback"
        );
        assert!(
            !action.applied(),
            "{name} readback left the mutation applied"
        );
        let _ = std::fs::remove_dir_all(directory);
    }
}

#[test]
fn task_scoped_dry_run_requires_a_nonzero_population_and_real_pending_change() {
    for (name, dry_run) in [
        ("no-effect", state(false, 0, 0, 0)),
        ("no-eligible-task", state(false, 0, 0, 1)),
    ] {
        let directory = temp_dir(name);
        let action = FakeAction::new().with_dry_run_state(dry_run);
        let result = run_audited_action_with_audit_path(
            "dry-run-evidence",
            &action,
            apply_policy(),
            &directory.join("audit.jsonl"),
        );
        assert!(result.is_err(), "{name} dry run was accepted");
        assert!(!action.events().contains(&"apply"), "{name} reached apply");
        assert!(!action.applied());
        let _ = std::fs::remove_dir_all(directory);
    }
}

#[test]
fn legitimate_system_wide_effect_can_have_no_task_population() {
    let directory = temp_dir("system-wide-zero-task");
    let action = FakeAction::new()
        .with_system_wide_state()
        .with_effect_scope(ActionEffectScope::Irq)
        .with_requires_explicit_target(false)
        .with_dry_run_state(state(false, 0, 0, 1))
        .with_verify_state(state(true, 0, 0, 0));
    let mut policy = ActionRunPolicy::apply_medium_risk(ActionSource::Test, false);
    policy.policy.allow_medium_risk_apply = true;
    policy.policy.allow_system_wide_apply = true;
    policy
        .policy
        .allowed_effect_scopes
        .insert(ActionEffectScope::Irq);
    let result = run_audited_action_with_audit_path(
        "system-wide-evidence",
        &action,
        policy,
        &directory.join("audit.jsonl"),
    );
    assert!(
        result.is_ok(),
        "valid system-wide readback was refused: {result:?}"
    );
    assert!(action.applied());
    assert!(!action.rolled_back());
    let _ = std::fs::remove_dir_all(directory);
}
