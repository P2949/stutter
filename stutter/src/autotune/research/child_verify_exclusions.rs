//! "No authorized build was eligible" and "pressure control not needed" leave no study directory, so
//! each is decided again from the campaign's own sealed runs and recorded results.

use std::{collections::BTreeMap, fs::File};

use super::{
    ResearchIntentV1,
    child_ledger::Disposition,
    child_study::{ChildStudy, Stage, StudyResult},
};

/// Studies the ledger decided after running them, whose directory is absent: a subset of valid
/// children must not stand for the whole recorded funnel.
/// A study with no directory stands on the controller's ledger line alone, so "no authorized
/// build was eligible" is decided again from the campaign's own sealed runs and frozen rules.
pub(super) fn unsupported_exclusions(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
) -> anyhow::Result<Vec<String>> {
    use super::funnel_driver::{NoEligibleSource, production_inputs};
    let dispositions = super::child_ledger::read_dispositions(campaign, uid, parent)?;
    let mut owed = owed_controls(&dispositions);
    owed.extend(affordable_deferrals(
        &super::child_study::plan(parent)?,
        &dispositions,
        &super::child_ledger::read_attempts(campaign, uid, parent)?,
        scientific_attempts(parent)?,
        u32::try_from(parent.tools.len())?,
    ));
    let excluded: Vec<_> = dispositions
        .into_iter()
        .filter(|study| {
            study.result == Some(StudyResult::Blocked)
                && study.reason == "BlockedNoEligibleSource"
                && !matches!(study.stage, Stage::Init | Stage::Screen)
        })
        .collect();
    if excluded.is_empty() {
        return Ok(owed);
    }
    let rules = super::child_ledger::read_rules(campaign, uid, parent)?;
    let mut select = production_inputs(
        campaign.try_clone()?,
        parent.clone(),
        std::sync::Arc::new(std::sync::Mutex::new(rules)),
    );
    let planned = super::child_study::plan(parent)?;
    let mut unsupported: Vec<String> = excluded
        .into_iter()
        .filter(|decided| {
            !planned
                .iter()
                .find(|study| study.study_sha256 == decided.study_sha256)
                .is_some_and(|study| {
                    select(study)
                        .is_err_and(|error| error.downcast_ref::<NoEligibleSource>().is_some())
                })
        })
        .map(|study| study.study_sha256[..16].to_owned())
        .collect();
    unsupported.extend(owed);
    Ok(unsupported)
}

/// Pressure controls recorded as not needed although the recorded results owe them: no action study
/// qualified, no other control did, and this action's study found nothing to do.
fn owed_controls(studies: &[Disposition]) -> Vec<String> {
    let qualified = |study: &&Disposition| study.result == Some(StudyResult::Qualified);
    if studies
        .iter()
        .filter(qualified)
        .any(|study| matches!(study.stage, Stage::Action(_)))
    {
        return Vec::new();
    }
    studies
        .iter()
        .filter(|control| control.reason == "PressureControlNotNeeded")
        .filter(|control| {
            let Stage::PressureControl(action) = control.stage else {
                return false;
            };
            let controlled = studies.iter().filter(qualified).any(|other| {
                matches!(other.stage, Stage::PressureControl(_)) && other.stage != control.stage
            });
            !controlled
                && studies.iter().any(|study| {
                    study.stage == Stage::Action(action)
                        && study.result == Some(StudyResult::Unqualified)
                        && study.reason == "ActionNotIndicated"
                })
        })
        .map(|control| control.study_sha256[..16].to_owned())
        .collect()
}

/// The attempts the scientific runner starts with: the intent's allowance less what the dedicated fault and
/// cancellation obligations reserve, exactly as the production funnel initializes it.
fn scientific_attempts(parent: &ResearchIntentV1) -> anyhow::Result<u32> {
    Ok(super::fault_matrix::ObligationPlanV1::for_intent(parent)?.scientific_attempt_limit(parent))
}

/// Studies recorded as deferred for budget although the attempts left when their turn came covered the most they could
/// ever need. Decisions are recorded in plan order, so what was left is what the earlier studies had not used.
fn affordable_deferrals(
    plan: &[ChildStudy],
    studies: &[Disposition],
    attempts: &BTreeMap<String, u32>,
    max_attempts: u32,
    tools: u32,
) -> Vec<String> {
    let mut left = max_attempts;
    let mut affordable = Vec::new();
    for study in studies {
        if study.result == Some(StudyResult::DeferredBudget)
            && study.reason == "DeferredBudget"
            && let Some(planned) = plan.iter().find(|p| p.study_sha256 == study.study_sha256)
        {
            // A pilot runs every arm that survived screening; at most that is every tool.
            let most = match study.stage {
                Stage::Pilot => (1..=tools)
                    .map(super::pilot_rule::pilot_attempts)
                    .max()
                    .unwrap_or(planned.min_attempts),
                _ => planned.min_attempts,
            };
            if most.max(planned.min_attempts) <= left {
                affordable.push(study.study_sha256[..16].to_owned());
            }
        }
        left = left.saturating_sub(attempts.get(&study.study_sha256).copied().unwrap_or(0));
    }
    affordable
}

#[cfg(test)]
mod tests {
    use super::{
        BTreeMap, ChildStudy, Disposition, Stage, StudyResult, affordable_deferrals, owed_controls,
    };
    use crate::autotune::research::{ResearchAction, child_study::Profile};

    #[test]
    fn the_attempts_left_for_a_deferral_exclude_what_the_dedicated_obligations_reserve() {
        let mut intent = crate::autotune::research::tests::intent();
        // A long unit with a scene gives the dedicated slots something to reserve.
        intent.max_attempts = 200;
        intent.max_evidence_bytes = 256 * 1024 * 1024;
        intent.max_active_seconds = 28_000;
        intent.deadline_unix_seconds = intent.issued_unix_seconds + 40_000;
        intent.long_attempt_seconds = Some(1_800);
        intent.long_work_unit = Some(crate::autotune::research::long_session::LongWorkUnit {
            id: "fixture".into(),
            duration_seconds: 1_200,
            definition_sha256: "1".repeat(64),
            route_sha256: "2".repeat(64),
            script_sha256: "3".repeat(64),
            helper_sha256: None,
            destination_sha256: None,
            scene: Some(crate::autotune::research::scene_witness::SceneContract {
                provider: "fixture".into(),
                scene_sha256: "4".repeat(64),
                route_markers: vec!["start".into()],
                load_deadline_seconds: 60,
                max_silence_seconds: 5,
            }),
        });
        let plan =
            crate::autotune::research::fault_matrix::ObligationPlanV1::for_intent(&intent).unwrap();
        let allowance = super::scientific_attempts(&intent).unwrap();
        assert_eq!(allowance, intent.max_attempts - plan.reserved_attempts);
        assert!(plan.reserved_attempts > 0 && allowance < intent.max_attempts);
    }

    #[test]
    fn a_study_the_remaining_attempts_covered_was_not_deferred_for_budget() {
        let row = |digest: &str, result, reason: &str| Disposition {
            study_sha256: digest.repeat(64),
            profile: Profile::Cpu,
            stage: Stage::Action(ResearchAction::CpuAffinityProfile),
            result: Some(result),
            reason: reason.into(),
        };
        let plan: Vec<ChildStudy> = ["a", "b"]
            .iter()
            .map(|digest| ChildStudy {
                study_sha256: digest.repeat(64),
                profile: Profile::Cpu,
                stage: Stage::Action(ResearchAction::CpuAffinityProfile),
                min_attempts: 8,
                depends_on: Vec::new(),
            })
            .collect();
        let studies = [
            row("a", StudyResult::Qualified, "Qualified"),
            row("b", StudyResult::DeferredBudget, "DeferredBudget"),
        ];
        let spent = BTreeMap::from([("a".repeat(64), 8)]);
        assert!(affordable_deferrals(&plan, &studies, &spent, 15, 3).is_empty());
        assert_eq!(
            affordable_deferrals(&plan, &studies, &spent, 16, 3),
            vec!["b".repeat(16)]
        );
    }

    #[test]
    fn a_control_the_results_owe_was_not_unneeded() {
        let row = |digest: &str, stage, result, reason: &str| Disposition {
            study_sha256: digest.repeat(64),
            profile: Profile::Cpu,
            stage,
            result: Some(result),
            reason: reason.into(),
        };
        let action = ResearchAction::CpuAffinityProfile;
        let mut studies = vec![
            row(
                "a",
                Stage::Action(action),
                StudyResult::Unqualified,
                "ActionNotIndicated",
            ),
            row(
                "b",
                Stage::PressureControl(action),
                StudyResult::Blocked,
                "PressureControlNotNeeded",
            ),
        ];
        assert_eq!(owed_controls(&studies), vec!["b".repeat(16)]);
        studies[0].result = Some(StudyResult::Qualified);
        assert!(owed_controls(&studies).is_empty());
    }
}
