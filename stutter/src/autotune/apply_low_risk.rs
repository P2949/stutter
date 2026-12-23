//! The one low-risk action a candidate can become: a CPU-affinity profile.
use crate::{
    actions::cpu_affinity::CpuAffinityProfileAction, autotune::planning::candidate::CandidateAction,
};

pub fn action_from_candidate(
    candidate: CandidateAction,
) -> anyhow::Result<(String, CpuAffinityProfileAction)> {
    match candidate {
        CandidateAction::CpuAffinityProfile { plan } => Ok((
            plan.profile_name,
            CpuAffinityProfileAction {
                restore_path: None,
                tree_pid: plan.tree_pid,
                profile: plan.profile,
                force_restore_overwrite: false,
            },
        )),
        other => anyhow::bail!(
            "apply-low-risk supports CPU-affinity profile actions only; candidate '{}' action_kind={} safety={:?} required_mode={}",
            other.candidate_name(),
            other.action_kind(),
            other.safety_class(),
            crate::daemon_policy::DaemonMode::ApplyMediumRisk
        ),
    }
}
