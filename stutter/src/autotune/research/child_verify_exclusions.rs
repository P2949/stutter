//! "No authorized build was eligible" and "pressure control not needed" leave no study directory, so
//! each is decided again from the campaign's own sealed runs and recorded results.

use std::fs::File;

use super::{
    ResearchIntentV1,
    child_ledger::Disposition,
    child_study::{Stage, StudyResult},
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
    let owed = owed_controls(&dispositions);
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

#[cfg(test)]
mod tests {
    use super::{Disposition, Stage, StudyResult, owed_controls};
    use crate::autotune::research::{ResearchAction, child_study::Profile};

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
