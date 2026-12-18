//! The smallest usable campaign under tight attempt limits (Audit 49 §8 step 2): whatever the limit, the campaign ends,
//! every study has a recorded decision, nothing runs past the limit, and what ran verifies independently.

use super::*;
use crate::autotune::research::driver::Step;

#[test]
fn every_tight_attempt_limit_ends_decided_within_the_limit_and_verifies() {
    for limit in [1_u32, 2, 3, 5, 7, 9, 14] {
        let (root, results, mut driver, parent, campaign) =
            composed(Vec::new(), true, Some("c".repeat(64)), &|intent| {
                intent.max_attempts = limit;
            });
        let mut done = false;
        for _ in 0..4_000 {
            match driver.tick(&mut || Ok(())).unwrap() {
                Step::Done => {
                    done = true;
                    break;
                }
                Step::OwnershipUnresolved(reason) => panic!("limit {limit}: {reason}"),
                _ => {}
            }
        }
        assert!(
            done,
            "limit {limit}: never ended: {:?}",
            driver.dispositions()
        );
        let run = Finished {
            _root: root,
            results,
            driver,
            parent,
            campaign,
        };
        let all = run.driver.dispositions();
        assert!(
            all.iter().all(|d| d.result.is_some()),
            "limit {limit}: an undecided study: {all:#?}"
        );
        let ran = all
            .iter()
            .filter(|d| d.result == Some(StudyResult::Qualified))
            .count();
        assert!(
            u32::try_from(ran).unwrap() <= limit.max(1) * 9,
            "limit {limit}: {ran} studies ran"
        );
        let verified = verify(&run);
        assert!(
            verified.missing.is_empty(),
            "limit {limit}: {:?}",
            verified.missing
        );
        assert_eq!(verified.budget_problem, None, "limit {limit}");
        assert!(
            verified.children.iter().all(|c| c.problem.is_none()),
            "limit {limit}"
        );
    }
}

/// An interruption at any point of the smallest campaign leaves it ended, every study decided, and verifying: the
/// interrupted try is kept, the retry is a new try, and nothing is run past the limit (Audit 49 §8 step 2).
#[test]
fn an_interruption_anywhere_in_the_smallest_campaign_still_ends_decided_and_verifying() {
    for after in [0_u32, 1, 3, 6, 11] {
        super::interrupt_after(after);
        let (root, results, mut driver, parent, campaign) =
            composed(Vec::new(), true, Some("c".repeat(64)), &|intent| {
                intent.max_attempts = 14;
            });
        let mut done = false;
        for _ in 0..4_000 {
            match driver.tick(&mut || Ok(())).unwrap() {
                Step::Done => {
                    done = true;
                    break;
                }
                Step::OwnershipUnresolved(reason) => panic!("after {after}: {reason}"),
                _ => {}
            }
        }
        assert!(
            done,
            "after {after}: never ended: {:?}",
            driver.dispositions()
        );
        let run = Finished {
            _root: root,
            results,
            driver,
            parent,
            campaign,
        };
        assert!(
            run.driver.dispositions().iter().all(|d| d.result.is_some()),
            "after {after}"
        );
        let verified = verify(&run);
        assert!(verified.missing.is_empty(), "after {after}");
        assert_eq!(verified.budget_problem, None, "after {after}");
        assert!(
            verified.children.iter().all(|c| c.problem.is_none()),
            "after {after}"
        );
    }
}
