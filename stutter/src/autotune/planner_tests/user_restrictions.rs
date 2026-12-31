//! Planner denials for CPU placement that would widen a set somebody restricted.

use super::{super::CandidateDenyReason, support::*};
use crate::{autotune::controller::ControllerRuntimeState, daemon_policy::DaemonMode};

#[test]
fn affinity_that_would_widen_a_users_restriction_is_denied_and_narrowing_is_not() {
    // The candidate asks for CPU 0.
    for (current, widens) in [("2-3", true), ("unreadable", true), ("0-7", false)] {
        let observation = observation_with_cpu_affinity(current);
        let mut dry_runner = CountingDryRunner::default();

        let evaluation = evaluate_candidate_with_runner(
            &policy(DaemonMode::ApplyLowRisk),
            &observation,
            &observation.capabilities,
            &ControllerRuntimeState::default(),
            cpu_affinity_candidate("respects-restriction"),
            1.0,
            &mut dry_runner,
        );

        assert_eq!(
            evaluation
                .deny_reasons
                .contains(&CandidateDenyReason::UserExplicitSetting),
            widens,
            "{current}"
        );
    }
}

#[test]
fn a_restricted_thread_matched_by_its_process_name_is_not_widened() {
    let mut observation = observation_with_cpu_affinity("0");
    let mut worker = observation.active_tasks[0].clone();
    worker.tid = (1235).into();
    worker.comm = "Worker 3".to_owned();
    observation.active_tasks.push(worker);
    if let Some(snapshot) = observation.active_config_snapshot.as_mut() {
        snapshot.affinity.per_tid.insert(1235, "2".to_owned());
    }
    let mut candidate = cpu_affinity_candidate("by-process-name");
    if let crate::autotune::planning::candidate::CandidateAction::CpuAffinityProfile { plan } =
        &mut candidate
    {
        plan.profile.rules[0].match_class = Vec::new();
        plan.profile.rules[0].match_comm =
            vec![crate::process_tree::CompiledPattern::new("game-main".to_owned()).unwrap()];
    }
    let mut dry_runner = CountingDryRunner::default();

    let evaluation = evaluate_candidate_with_runner(
        &policy(DaemonMode::ApplyLowRisk),
        &observation,
        &observation.capabilities,
        &ControllerRuntimeState::default(),
        candidate,
        1.0,
        &mut dry_runner,
    );

    assert!(
        evaluation
            .deny_reasons
            .contains(&CandidateDenyReason::UserExplicitSetting),
        "{:?}",
        evaluation.deny_reasons
    );
}
