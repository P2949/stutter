use crate::{
    autotune::{
        objective::ObjectiveKind,
        planning::{
            candidate::CandidateAction,
            profile_candidates::{
                generate_profile_candidates_for_observation,
                generate_topology_aware_profile_candidates,
            },
        },
        providers::{CandidateProposal, CandidateProvider, CandidateProviderInput},
        situation::SituationKind,
    },
    topology::TopologyModel,
};

#[derive(Default)]
pub struct CpuAffinityProvider;

impl CandidateProvider for CpuAffinityProvider {
    fn family(&self) -> &'static str {
        "cpu_affinity_profile"
    }

    fn propose(&self, input: &CandidateProviderInput<'_>) -> Vec<CandidateProposal> {
        let Some(tree_pid) = input.observation.target_root_pid else {
            return Vec::new();
        };

        let candidates = if input.profiles.is_empty() {
            TopologyModel::read()
                .map(|topology| generate_topology_aware_profile_candidates(&topology, tree_pid))
                .unwrap_or_default()
        } else {
            generate_profile_candidates_for_observation(input.profiles, input.observation)
        };

        candidates
            .into_iter()
            .filter_map(|mut candidate| {
                route_objective(&mut candidate, input.observation.primary_situation);
                if let CandidateAction::CpuAffinityProfile { plan } = &mut candidate {
                    plan.tree_starttime_ticks = input
                        .observation
                        .workload_identity
                        .as_ref()
                        .filter(|identity| identity.root_pid == tree_pid)
                        .and_then(|identity| identity.process_starttime_ticks);
                }
                let rank_hint =
                    rank_for_candidate(&candidate, input.observation.primary_situation)?;
                Some(CandidateProposal {
                    candidate,
                    provider: self.family(),
                    // No surer than the weaker of who is focused and what is wrong with it.
                    confidence: weaker_confidence(
                        input.observation.focus_confidence,
                        input.observation.situation.confidence,
                    ),
                    deny_reasons: Vec::new(),
                    rank_hint: u32::from(rank_hint),
                })
            })
            .collect()
    }
}

/// The lower of two confidences; one that is not finite makes the result zero rather than being ignored.
fn weaker_confidence(focus: f32, situation: f32) -> f32 {
    if focus.is_finite() && situation.is_finite() {
        focus.min(situation)
    } else {
        0.0
    }
}

/// Scheduler pressure on a game is judged by the game's own runnable latency, not by the composite
/// StutterScore. Other contexts keep their objective until they have their own contract.
fn route_objective(candidate: &mut CandidateAction, situation: SituationKind) {
    if situation == SituationKind::GameCpuSchedulerPressure
        && let CandidateAction::CpuAffinityProfile { plan } = candidate
    {
        plan.objective = ObjectiveKind::GameRunnableLatency;
    }
}

fn rank_for_candidate(candidate: &CandidateAction, situation: SituationKind) -> Option<u8> {
    let name = candidate.candidate_name().to_ascii_lowercase();

    match situation {
        SituationKind::GameCpuSchedulerPressure | SituationKind::GameFocused => {
            if name.contains("game-isolate-render") {
                Some(0)
            } else if name.contains("avoid-smt-contention") {
                Some(1)
            } else if name.contains("wine-server-dedicated") {
                Some(2)
            } else if name.contains("helper-spread") {
                Some(3)
            } else if name.contains("game") || name.contains("wine") || name.contains("helper") {
                Some(10)
            } else {
                None
            }
        }
        SituationKind::CompositorPressure => {
            if name.contains("game-compositor-separate") {
                Some(0)
            } else if name.contains("compositor") {
                Some(1)
            } else {
                None
            }
        }
        SituationKind::CpuPressure => {
            if name.contains("avoid-smt-contention") {
                Some(0)
            } else if name.contains("helper-spread") {
                Some(1)
            } else {
                None
            }
        }
        _ => None,
    }
}
