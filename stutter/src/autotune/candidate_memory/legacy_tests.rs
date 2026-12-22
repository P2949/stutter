//! A record written before identity summaries existed: it still holds back a candidate that was reverted, and it never
//! speaks for one that was kept.
use super::{
    tests::{context_with_distribution, fake_candidate},
    *,
};
use crate::{
    actions::{ActionId, SafetyClass},
    autotune::planning::candidate::CandidateAction,
    process_tree::TaskClass,
};

fn record(
    memory: &mut CandidateMemory,
    candidate: &CandidateAction,
    context: &CandidateContextHashInput,
    result: CandidateMemoryResult,
) {
    memory.record_result(CandidateResultRecordInput {
        candidate,
        context,
        now_unix_nanos: 1_000,
        result,
        diagnostic_baseline_raw_score_total: Some(100),
        diagnostic_current_raw_score_total: Some(120),
        rollback_reason: None,
        cooldown_expires_unix_nanos: Some(10_000),
    });
}

#[test]
fn a_legacy_record_without_a_summary_keeps_its_cooldown_but_grants_no_credit() {
    let context = context_with_distribution(vec![model::CandidateClassCount {
        class: TaskClass::Game,
        count: 4,
    }]);
    let reverted = fake_candidate();
    let kept = CandidateAction::fake(
        ActionId::new("cpu-affinity-profile:kept".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let mut memory = CandidateMemory::default();
    record(
        &mut memory,
        &reverted,
        &context,
        CandidateMemoryResult::Reverted,
    );
    record(&mut memory, &kept, &context, CandidateMemoryResult::Kept);
    // Fresh records carry a summary, so both are seen.
    assert!(
        memory
            .cooldown_remaining_for_workload_action(&reverted, &context, 2_000)
            .is_some()
    );
    assert!(memory.last_for_workload_action(&kept, &context).is_some());
    // The same records as an older store held them: no summary.
    for entry in &mut memory.workload_actions {
        entry.identity_summary = None;
    }
    assert!(
        memory
            .cooldown_remaining_for_workload_action(&reverted, &context, 2_000)
            .is_some(),
        "a legacy revert stopped holding its candidate back"
    );
    assert!(
        memory.last_for_workload_action(&kept, &context).is_none(),
        "a legacy kept record spoke for the candidate"
    );
    assert!(memory.workload_rank_hint(&kept, &context).is_none());
}

#[test]
fn an_unknown_topology_keeps_cooldowns_but_shares_no_credit() {
    let mut context = context_with_distribution(vec![model::CandidateClassCount {
        class: TaskClass::Game,
        count: 4,
    }]);
    context.cpu_topology_signature = Some("inventory+unknown-topology+boot".to_owned());
    let reverted = fake_candidate();
    let kept = CandidateAction::fake(
        ActionId::new("cpu-affinity-profile:kept".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let mut memory = CandidateMemory::default();
    record(
        &mut memory,
        &reverted,
        &context,
        CandidateMemoryResult::Reverted,
    );
    record(&mut memory, &kept, &context, CandidateMemoryResult::Kept);
    assert!(
        memory
            .cooldown_remaining_for_workload_action(&reverted, &context, 2_000)
            .is_some()
    );
    assert!(memory.workload_rank_hint(&kept, &context).is_none());
}

#[test]
fn a_kept_result_speaks_only_for_the_topology_it_was_measured_on() {
    let mut context = context_with_distribution(vec![model::CandidateClassCount {
        class: TaskClass::Game,
        count: 4,
    }]);
    context.cpu_topology_signature = Some("inventory+eight-cpus+boot".to_owned());
    let reverted = fake_candidate();
    let kept = CandidateAction::fake(
        ActionId::new("cpu-affinity-profile:kept".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let mut memory = CandidateMemory::default();
    record(
        &mut memory,
        &reverted,
        &context,
        CandidateMemoryResult::Reverted,
    );
    record(&mut memory, &kept, &context, CandidateMemoryResult::Kept);
    assert_eq!(memory.workload_rank_hint(&kept, &context), Some(-100));

    let mut hotplugged = context.clone();
    hotplugged.cpu_topology_signature = Some("inventory+six-cpus+boot".to_owned());
    assert!(memory.workload_rank_hint(&kept, &hotplugged).is_none());
    assert!(
        memory
            .cooldown_remaining_for_workload_action(&reverted, &hotplugged, 2_000)
            .is_some(),
        "a topology change cleared a cooldown"
    );
    // A store written before the signature was kept.
    for entry in &mut memory.workload_actions {
        entry.topology_signature = None;
    }
    assert!(memory.workload_rank_hint(&kept, &context).is_none());
}

#[test]
fn a_result_keeps_the_environment_it_was_measured_in() {
    let context = context_with_distribution(Vec::new());
    let mut memory = CandidateMemory::default();
    record(
        &mut memory,
        &fake_candidate(),
        &context,
        CandidateMemoryResult::Kept,
    );
    assert_eq!(
        memory.records[0].environment.as_deref(),
        Some(&crate::daemon::state::DaemonProfileEnvironment::current())
    );
    let mut stored = serde_json::to_value(&memory.records[0]).unwrap();
    stored.as_object_mut().unwrap().remove("environment");
    let legacy: CandidateMemoryRecord = serde_json::from_value(stored).unwrap();
    assert!(legacy.environment.is_none());
}
