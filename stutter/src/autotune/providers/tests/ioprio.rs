use super::*;
use crate::autotune::situation_model::MIN_OVERLAP_EVENTS;

#[test]
fn ionice_provider_never_lowers_the_important_tree_without_a_measured_offender() {
    let policy = apply_medium_policy_with_compile_cgroup();
    let provider = IoPrioProvider;
    let mut observation = provider_observation(SituationKind::IoPressure, FocusGroupKind::Desktop);
    observation.capabilities.ionice_available = true;
    observation.active_tasks = vec![
        provider_task(1234, 1234, "game", TaskClass::Game),
        provider_task(1235, 1234, "game-worker", TaskClass::GameWorkerThread),
        provider_task(1236, 1234, "helper", TaskClass::Helper),
        provider_task(1237, 1234, "pipewire", TaskClass::AudioRealtime),
        provider_task(1238, 1234, "compositor", TaskClass::Compositor),
        provider_task(1239, 1234, "unknown", TaskClass::Unknown),
    ];
    let system_context = system_context_for_observation(&observation);
    let input = CandidateProviderInput {
        observation: &observation,
        daemon_policy: &policy,
        capabilities: &observation.capabilities,
        system_health: &observation.system_health,
        system_context: &system_context,
        controller_state: &ControllerRuntimeState::default(),
        profiles: &[],
    };

    // Generic I/O pressure has no measured competing offender, and the game tree is the
    // important workload: nothing is proposed, whatever tasks it contains.
    assert!(provider.propose(&input).is_empty());
}

#[test]
fn ionice_provider_stays_silent_without_measured_block_io_evidence() {
    let policy = apply_medium_policy_with_compile_cgroup();
    let provider = IoPrioProvider;
    let mut observation =
        provider_observation(SituationKind::BrowserIoPressure, FocusGroupKind::Browser);
    observation.capabilities.ionice_available = true;
    observation.active_tasks = vec![
        provider_task(1234, 1234, "firefox", TaskClass::BrowserForeground),
        provider_task(1235, 1234, "Web Content", TaskClass::BrowserRenderer),
    ];
    let proposals = |observation: &AutotuneObservation| {
        let system_context = system_context_for_observation(observation);
        provider
            .propose(&CandidateProviderInput {
                observation,
                daemon_policy: &policy,
                capabilities: &observation.capabilities,
                system_health: &observation.system_health,
                system_context: &system_context,
                controller_state: &ControllerRuntimeState::default(),
                profiles: &[],
            })
            .len()
    };

    for weak in [None, Some(0), Some(MIN_OVERLAP_EVENTS - 1)] {
        observation.objective_signals.block_io_overlap_count = weak;
        assert_eq!(proposals(&observation), 0, "{weak:?}");
    }
    observation.objective_signals.block_io_overlap_count = Some(MIN_OVERLAP_EVENTS);
    assert_eq!(proposals(&observation), 1);
}
