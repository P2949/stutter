//! "No authorized build was eligible" and "pressure control not needed" leave no study directory, so
//! each is decided again from the campaign's own sealed runs and recorded results.

use std::{collections::BTreeMap, fs::File, os::fd::AsFd};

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
    // How many builds a pilot really had to run is rebuilt from its screen's own sealed runs, not taken from the record.
    let survivors = |pilot: &ChildStudy| sealed_survivors(campaign, uid, parent, pilot);
    owed.extend(affordable_deferrals(
        &super::child_study::plan(parent)?,
        &dispositions,
        &super::child_ledger::read_attempts(campaign, uid, parent)?,
        scientific_attempts(parent)?,
        u32::try_from(parent.tools.len())?,
        &super::child_ledger::read_recorded_needs(campaign, uid, parent)?,
        &survivors,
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
    recorded: &BTreeMap<String, u32>,
    survivors: &dyn Fn(&ChildStudy) -> anyhow::Result<Option<u32>>,
) -> Vec<String> {
    let mut left = max_attempts;
    let mut affordable = Vec::new();
    for study in studies {
        if study.result == Some(StudyResult::DeferredBudget)
            && study.reason == "DeferredBudget"
            && let Some(planned) = plan.iter().find(|p| p.study_sha256 == study.study_sha256)
        {
            // A pilot runs every arm that survived screening. With a sealed screen that number is known; without one
            // only the largest schedule, over every tool, can be shown to have fitted.
            // A sealed screen that cannot be read or judged leaves the deferral unverifiable, not fitted to the largest
            // schedule: it is reported, never quietly passed.
            let known_survivors = if study.stage == Stage::Pilot {
                match survivors(planned) {
                    Ok(known) => {
                        let known = known.filter(|arms| *arms >= 2);
                        // A need the ledger stated that the sealed screen does not reproduce is not a need that can be
                        // shown to have been the decision's, so the deferral is reported.
                        if let (Some(arms), Some(stated)) =
                            (known, recorded.get(&study.study_sha256))
                            && *stated != super::pilot_rule::pilot_attempts(arms)
                        {
                            affordable.push(study.study_sha256[..16].to_owned());
                            left = left.saturating_sub(
                                attempts.get(&study.study_sha256).copied().unwrap_or(0),
                            );
                            continue;
                        }
                        known
                    }
                    Err(_) => {
                        affordable.push(study.study_sha256[..16].to_owned());
                        left = left.saturating_sub(
                            attempts.get(&study.study_sha256).copied().unwrap_or(0),
                        );
                        continue;
                    }
                }
            } else {
                None
            };
            let need = match study.stage {
                Stage::Pilot => match known_survivors {
                    Some(arms) => super::pilot_rule::pilot_attempts(arms),
                    None => (1..=tools)
                        .map(super::pilot_rule::pilot_attempts)
                        .max()
                        .unwrap_or(planned.min_attempts)
                        .max(planned.min_attempts),
                },
                _ => planned.min_attempts,
            };
            if need <= left {
                affordable.push(study.study_sha256[..16].to_owned());
            }
        }
        left = left.saturating_sub(attempts.get(&study.study_sha256).copied().unwrap_or(0));
    }
    affordable
}

/// How many builds survived a pilot's screen, from the screen's own sealed runs. `Ok(None)`: the screen never ran (it has
/// no directory), so only the full schedule can be shown to have fitted. `Err`: the screen is there but cannot be read or
/// judged, which is not the same as absent (A48-07).
fn sealed_survivors(
    campaign: &File,
    uid: u32,
    parent: &ResearchIntentV1,
    pilot: &ChildStudy,
) -> anyhow::Result<Option<u32>> {
    let screen = super::arm_selection::screen_of(parent, pilot)?;
    let present = match crate::syscall::openat_dir_nofollow(campaign.as_fd(), "studies") {
        Ok(studies) => {
            match crate::syscall::openat_dir_nofollow(studies.as_fd(), &screen.study_sha256[..16]) {
                Ok(_) => true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => return Err(error.into()),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    if !present {
        return Ok(None);
    }
    let fps = super::arm_selection::screen_fps(campaign, uid, &screen)?;
    Ok(Some(u32::try_from(
        super::arm_selection::viable_sources(parent, &fps).len(),
    )?))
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
                max_progress_gap_seconds: 600,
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
        assert!(
            affordable_deferrals(&plan, &studies, &spent, 15, 3, &BTreeMap::new(), &|_| Ok(
                None
            ))
            .is_empty()
        );
        assert_eq!(
            affordable_deferrals(&plan, &studies, &spent, 16, 3, &BTreeMap::new(), &|_| Ok(
                None
            )),
            vec!["b".repeat(16)]
        );
    }

    #[test]
    fn a_pilot_deferral_is_judged_by_the_builds_that_really_survived_screening() {
        let digest = "c".repeat(64);
        let plan = [ChildStudy {
            study_sha256: digest.clone(),
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            min_attempts: super::super::pilot_rule::pilot_attempts(6),
            depends_on: Vec::new(),
        }];
        let studies = [Disposition {
            study_sha256: digest,
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            result: Some(StudyResult::DeferredBudget),
            reason: "DeferredBudget".into(),
        }];
        let two = super::super::pilot_rule::pilot_attempts(2);
        let judged = |left, arms: Option<u32>| {
            !affordable_deferrals(
                &plan,
                &studies,
                &BTreeMap::new(),
                left,
                6,
                &BTreeMap::new(),
                &|_| Ok(arms),
            )
            .is_empty()
        };
        // Two builds survived and their schedule fitted: the deferral was not for budget.
        assert!(judged(two, Some(2)));
        assert!(!judged(two - 1, Some(2)));
        // Without a screen nothing smaller than the full schedule can be shown to have fitted.
        assert!(!judged(two, None));
    }

    #[test]
    fn a_pilot_whose_sealed_screen_cannot_be_judged_is_reported_not_fitted_to_the_full_schedule() {
        let digest = "c".repeat(64);
        let plan = [ChildStudy {
            study_sha256: digest.clone(),
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            min_attempts: super::super::pilot_rule::pilot_attempts(6),
            depends_on: Vec::new(),
        }];
        let studies = [Disposition {
            study_sha256: digest,
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            result: Some(StudyResult::DeferredBudget),
            reason: "DeferredBudget".into(),
        }];
        // Even with far too few attempts for the full schedule, an unreadable screen is reported.
        let unreadable = |_: &ChildStudy| Err(anyhow::anyhow!("sealed screen is torn"));
        let reported = affordable_deferrals(
            &plan,
            &studies,
            &BTreeMap::new(),
            0,
            6,
            &BTreeMap::new(),
            &unreadable,
        );
        assert_eq!(reported.len(), 1);
        // An absent screen with too few attempts is a justified deferral and is not reported.
        let absent = |_: &ChildStudy| Ok(None);
        assert!(
            affordable_deferrals(
                &plan,
                &studies,
                &BTreeMap::new(),
                0,
                6,
                &BTreeMap::new(),
                &absent
            )
            .is_empty()
        );
    }

    #[test]
    fn a_stated_need_the_sealed_screen_does_not_reproduce_is_reported() {
        let digest = "c".repeat(64);
        let plan = [ChildStudy {
            study_sha256: digest.clone(),
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            min_attempts: super::super::pilot_rule::pilot_attempts(6),
            depends_on: Vec::new(),
        }];
        let studies = [Disposition {
            study_sha256: digest.clone(),
            profile: Profile::Cpu,
            stage: Stage::Pilot,
            result: Some(StudyResult::DeferredBudget),
            reason: "DeferredBudget".into(),
        }];
        let three = super::super::pilot_rule::pilot_attempts(3);
        let two = super::super::pilot_rule::pilot_attempts(2);
        // Three builds survived and their schedule did not fit: justified when the ledger states that need.
        let three_arms = |_: &ChildStudy| Ok(Some(3));
        let stated = |need: u32| BTreeMap::from([(digest.clone(), need)]);
        let left = three - 1;
        let reported = |need: u32| {
            !affordable_deferrals(
                &plan,
                &studies,
                &BTreeMap::new(),
                left,
                6,
                &stated(need),
                &three_arms,
            )
            .is_empty()
        };
        assert!(!reported(three));
        // A deferral that states the smaller two-arm need fits within what was left and is not what the screen shows.
        assert!(reported(two));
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
