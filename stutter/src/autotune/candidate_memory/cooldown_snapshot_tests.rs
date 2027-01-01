//! The campaign's cooldown snapshot over memory the controller itself writes.

use super::{
    tests::{context_with_distribution, fake_candidate},
    *,
};
use crate::{
    actions::{ActionId, SafetyClass},
    autotune::{planning::candidate::CandidateAction, research::cooldown_record::CooldownSnapshot},
    process_tree::TaskClass,
};

#[test]
fn each_cooling_action_is_counted_once_with_its_longest_wait() {
    const SECOND: u128 = 1_000_000_000;
    let context = context_with_distribution(vec![model::CandidateClassCount {
        class: TaskClass::Game,
        count: 4,
    }]);
    let first = fake_candidate();
    let second = CandidateAction::fake(
        ActionId::new("cpu-affinity-profile:other".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let mut memory = CandidateMemory::default();
    for (candidate, until) in [(&first, 40 * SECOND), (&second, 70 * SECOND)] {
        memory.record_result(CandidateResultRecordInput {
            candidate,
            context: &context,
            now_unix_nanos: 1_000,
            result: CandidateMemoryResult::Reverted,
            diagnostic_baseline_raw_score_total: Some(100),
            diagnostic_current_raw_score_total: Some(120),
            rollback_reason: None,
            cooldown_expires_unix_nanos: Some(until),
        });
    }
    // Both the action's record and the workload's memory of it hold each one back.
    assert!(!memory.records.is_empty() && !memory.workload_actions.is_empty());
    let snapshot = CooldownSnapshot::of(None, &memory, 10 * SECOND);
    assert_eq!(snapshot.actions_cooling, 2);
    assert_eq!(snapshot.longest_action_remaining_seconds, Some(60));
    let snapshot = CooldownSnapshot::of(None, &memory, 50 * SECOND);
    assert_eq!(snapshot.actions_cooling, 1);
    assert_eq!(snapshot.longest_action_remaining_seconds, Some(20));
    // A later result with no cooldown supersedes the earlier one: nothing holds the action back any more.
    memory.record_result(CandidateResultRecordInput {
        candidate: &second,
        context: &context,
        now_unix_nanos: 2_000,
        result: CandidateMemoryResult::Kept,
        diagnostic_baseline_raw_score_total: Some(100),
        diagnostic_current_raw_score_total: Some(90),
        rollback_reason: None,
        cooldown_expires_unix_nanos: None,
    });
    let snapshot = CooldownSnapshot::of(None, &memory, 50 * SECOND);
    assert_eq!(snapshot.actions_cooling, 0, "{snapshot:?}");
    // The same action measured without one in another context does not lift the wait held in this one.
    let other = CandidateContextHashInput {
        situation: crate::autotune::situation::SituationKind::IoPressure,
        ..context.clone()
    };
    for (context, now, until) in [(&context, 3_000, Some(90 * SECOND)), (&other, 4_000, None)] {
        memory.record_result(CandidateResultRecordInput {
            candidate: &first,
            context,
            now_unix_nanos: now,
            result: CandidateMemoryResult::Reverted,
            diagnostic_baseline_raw_score_total: Some(100),
            diagnostic_current_raw_score_total: Some(120),
            rollback_reason: None,
            cooldown_expires_unix_nanos: until,
        });
    }
    assert!(
        memory
            .cooldown_remaining_for_workload_action(&first, &context, 50 * SECOND)
            .is_some()
    );
    let snapshot = CooldownSnapshot::of(None, &memory, 50 * SECOND);
    assert_eq!(snapshot.actions_cooling, 1, "{snapshot:?}");
    assert_eq!(snapshot.longest_action_remaining_seconds, Some(40));
}
