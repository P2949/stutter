//! The synthetic campaign at the plan's full width: six builds through screens, pilots, confirmations, holdouts and
//! the matched CachyOS comparison, then independent verification of every child and the cumulative budget.

use super::*;
use crate::autotune::research::{ResearchTool, driver::Step};

pub(crate) fn six(intent: &mut ResearchIntentV1) {
    for (index, source) in [
        ProtonSource::ValveExperimental,
        ProtonSource::CachyOs,
        ProtonSource::CachyOsV3,
        ProtonSource::Em,
    ]
    .into_iter()
    .enumerate()
    {
        intent.tools.push(ResearchTool {
            source,
            identity_sha256: format!("{:064x}", index + 20),
        });
    }
    intent.max_evidence_bytes = 1024 * 1024 * 1024;
}

#[test]
fn six_builds_run_every_comparison_stage_and_the_campaign_verifies() {
    let (root, results, mut driver, parent, campaign) =
        composed(Vec::new(), true, Some("c".repeat(64)), &six);
    assert_eq!(parent.tools.len(), 6);
    let mut done = false;
    for _ in 0..40_000 {
        match driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => {
                done = true;
                break;
            }
            stopped @ (Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_)) => {
                panic!(
                    "the campaign stopped early: {stopped:?} after {:?}",
                    driver.dispositions()
                )
            }
            _ => {}
        }
    }
    assert!(done, "the campaign never finished");
    let run = Finished {
        _root: root,
        results,
        driver,
        parent,
        campaign,
    };
    let all = run.driver.dispositions();
    assert!(
        all.iter().all(|d| d.result == Some(StudyResult::Qualified)),
        "{all:#?}"
    );
    // Two profiles across screen, pilot, confirmation and holdout, and the matched CachyOS comparison.
    assert_eq!(all.len(), 9, "{all:#?}");
    let verified = verify(&run);
    assert!(verified.missing.is_empty());
    assert_eq!(verified.budget_problem, None);
    for child in &verified.children {
        assert_eq!(child.problem, None, "{}", child.study);
    }
    assert!(verified.all_verified());
}

/// Too few attempts for six builds: what cannot be afforded is recorded deferred or blocked, never run short, and the
/// campaign still ends and verifies what it did run.
#[test]
fn an_exhausted_budget_defers_what_does_not_fit_and_what_ran_still_verifies() {
    let (root, results, mut driver, parent, campaign) =
        composed(Vec::new(), true, Some("c".repeat(64)), &|intent| {
            six(intent);
            // Both screens and not one pilot.
            intent.max_attempts = 14;
        });
    let done = (0..4_000).any(|_| matches!(driver.tick(&mut || Ok(())).unwrap(), Step::Done));
    assert!(done, "{:?}", driver.dispositions());
    let run = Finished {
        _root: root,
        results,
        driver,
        parent,
        campaign,
    };
    let all = run.driver.dispositions();
    assert!(all.iter().all(|d| d.result.is_some()), "{all:#?}");
    let of = |result| all.iter().filter(|d| d.result == Some(result)).count();
    assert_eq!(of(StudyResult::Qualified), 2, "the screens: {all:#?}");
    assert_eq!(of(StudyResult::DeferredBudget), 2, "the pilots: {all:#?}");
    assert_eq!(
        of(StudyResult::Qualified) + of(StudyResult::DeferredBudget) + of(StudyResult::Blocked),
        all.len()
    );
    let verified = verify(&run);
    assert_eq!(verified.budget_problem, None);
    assert!(verified.children.iter().all(|c| c.problem.is_none()));
}

/// A cancellation in the middle of a study settles its attempt, owns nothing afterwards and decides no study it
/// prevented.
#[test]
fn a_cancellation_mid_campaign_settles_and_decides_nothing_it_prevented() {
    let (_root, _results, mut driver, _parent, _campaign) =
        composed(Vec::new(), true, Some("c".repeat(64)), &six);
    let started = (0..4_000).any(|_| {
        driver.tick(&mut || Ok(())).unwrap();
        driver
            .dispositions()
            .iter()
            .any(|d| d.result == Some(StudyResult::Qualified))
    });
    assert!(started);
    // A few more ticks, into the next study.
    for _ in 0..3 {
        driver.tick(&mut || Ok(())).unwrap();
    }
    driver.cancel();
    let ended = (0..100).find_map(|_| match driver.tick(&mut || Ok(())).unwrap() {
        Step::Cancelled => Some(true),
        Step::OwnershipUnresolved(reason) => panic!("{reason}"),
        _ => None,
    });
    assert_eq!(ended, Some(true));
    assert!(driver.is_quiescent());
    assert!(
        driver.dispositions().iter().any(|d| d.result.is_none()),
        "studies the cancellation prevented stay undecided"
    );
}
