//! A suggestion's objective and evidence come from the candidate that was planned, never from the dry-run record
//! that authorises it or from a default of the suggestion builder (PL-05, PL-10, LX-11).

use super::{
    super::{candidate::*, dry_run::*, executable_plan::*, suggestion::*},
    support::*,
};
use crate::{
    actions::{
        SafetyClass, TaskIdentity,
        nice::{NiceAction, NicePolicy},
    },
    autotune::objective::ObjectiveKind,
    profiles::Profile,
};

fn record_for(candidate: &CandidateAction, reason: Option<&str>) -> CandidateDryRunRecord {
    CandidateDryRunRecord {
        candidate_name: candidate.candidate_name().to_owned(),
        affected_tasks: 1,
        warnings: Vec::new(),
        safety_class: candidate.safety_class(),
        eligible: true,
        reason: reason.map(str::to_owned),
    }
}

#[test]
fn a_suggestion_takes_its_objective_and_evidence_from_the_candidate_alone() {
    let plan_dir = temp_candidate_plan_dir("suggestion-origin");
    let nice = CandidateAction::Nice {
        plan: NiceActionPlan {
            name: "nice-origin".to_owned(),
            action: NiceAction {
                targets: vec![TaskIdentity {
                    tid: (4321).into(),
                    process_pid: Some((4321).into()),
                    comm: Some("browser".to_owned()),
                    starttime_ticks: Some(9),
                }],
                nice: 5,
                policy: NicePolicy::default(),
            },
            target_root_pid: Some(4321),
            evidence: vec![CandidateEvidence::new("cpu_pressure", "high", 0.9)],
            objective: ObjectiveKind::DesktopInteractivity,
        },
    };
    // The builder's own default for an affinity suggestion is the stutter score; the candidate asks for another.
    let affinity = CandidateAction::CpuAffinityProfile {
        plan: CpuAffinityProfilePlan {
            profile_name: "game".to_owned(),
            profile: Profile {
                name: "game".to_owned(),
                rules: Vec::new(),
            },
            tree_pid: 1234,
            tree_starttime_ticks: None,
            objective: ObjectiveKind::GameRunnableLatency,
        },
    };
    let candidates = [nice, affinity];
    // A record's free text claims an objective and evidence of its own; it carries no field that could set them.
    let records: Vec<_> = candidates
        .iter()
        .map(|candidate| record_for(candidate, Some("objective=StutterScore evidence=forged")))
        .collect();

    let suggestions = suggestions_from_candidates_and_dry_run_records(
        &candidates,
        &records,
        &plan_dir,
        None,
        SafetyClass::ReversibleMediumRisk,
        "origin",
    )
    .unwrap();

    assert_eq!(suggestions.len(), candidates.len());
    for (suggestion, candidate) in suggestions.iter().zip(&candidates) {
        assert_eq!(suggestion.objective, candidate.objective());
        assert_eq!(suggestion.evidence, candidate.evidence());
    }
    assert_eq!(suggestions[0].evidence.len(), 1);
    assert_eq!(suggestions[1].objective, ObjectiveKind::GameRunnableLatency);
}
