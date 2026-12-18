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

#[test]
fn the_cumulative_budgets_replay_from_what_the_children_sealed() {
    let run = run_campaign();
    let clean = verify(&run);
    assert_eq!(clean.budget_problem, None);
    assert!(clean.all_verified());

    let campaign_path = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let studies = campaign_path.join("studies");
    let first = std::fs::read_dir(&studies)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let record = first.join("budget.json");
    let original = std::fs::read(&record).unwrap();
    let rewrite = |bytes: &[u8]| {
        std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(&record, bytes).unwrap();
    };

    // A spend record that understates the sealed evidence is found.
    let mut spent: crate::autotune::research::campaign_budget::Spent =
        serde_json::from_slice(&original).unwrap();
    spent.evidence_bytes -= 1;
    rewrite(&serde_json::to_vec(&spent).unwrap());
    let problem = verify(&run).budget_problem.unwrap();
    assert!(
        problem.starts_with("BudgetEvidenceBytesMismatch"),
        "{problem}"
    );
    assert!(!verify(&run).all_verified());

    // A total over the authorized active time is found.
    spent = serde_json::from_slice(&original).unwrap();
    spent.active_seconds = u64::from(run.parent.max_active_seconds) + 1;
    rewrite(&serde_json::to_vec(&spent).unwrap());
    assert_eq!(
        verify(&run).budget_problem.as_deref(),
        Some("CampaignActiveSecondsExceeded")
    );

    // A child with no spend record is found rather than assumed free.
    std::fs::remove_file(&record).unwrap();
    let problem = verify(&run).budget_problem.unwrap();
    assert!(problem.starts_with("BudgetRecordMissing"), "{problem}");
}

thread_local! {
    /// How many more polls of the stand-in host report the desktop interrupting the attempt, counting down.
    static INTERRUPT_AFTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

type PollFeed = Box<dyn FnMut(&AttemptSlot, Option<crate::autotune::research::Treatment>) -> bool>;

thread_local! {
    /// What a test makes of each poll of the stand-in host: it may feed the observers, and answer that the attempt is
    /// still running.
    pub(crate) static POLL_FEED: std::cell::RefCell<Option<PollFeed>> = const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// The study the running attempt belongs to, as its child intent names it.
    static CHILD: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn note_child(study: Option<&str>) {
    CHILD.with(|child| *child.borrow_mut() = study.map(str::to_owned));
}

pub(crate) fn child() -> Option<String> {
    CHILD.with(|child| child.borrow().clone())
}

/// What a poll of the stand-in host reports instead of finishing: an interruption once, or still running while the
/// test's feed says so.
pub(crate) fn on_poll(
    slot: &AttemptSlot,
    treatment: Option<crate::autotune::research::Treatment>,
) -> Option<crate::autotune::research::driver::Progress> {
    use crate::autotune::research::driver::Progress;
    if interrupt_now() {
        return Some(Progress::Failed {
            class: crate::autotune::research::driver_failure::FailureClass::Interrupted,
            code: "DesktopInterrupted".into(),
        });
    }
    POLL_FEED
        .with(|feed| {
            feed.borrow_mut()
                .as_mut()
                .is_some_and(|feed| feed(slot, treatment))
        })
        .then_some(Progress::Running)
}

/// Whether this poll is the interrupted one: the host reports it once, `after` polls from the moment it was asked.
/// Whether an interruption asked for has not yet been reported.
pub(crate) fn interruption_pending() -> bool {
    INTERRUPT_AFTER.with(|left| left.get().is_some())
}

/// Make the stand-in host report the desktop interrupting the attempt that is polled `after` polls from now.
pub(crate) fn interrupt_after(after: u32) {
    INTERRUPT_AFTER.with(|left| left.set(Some(after)));
}

fn interrupt_now() -> bool {
    INTERRUPT_AFTER.with(|left| match left.get() {
        Some(0) => {
            left.set(None);
            true
        }
        Some(more) => {
            left.set(Some(more - 1));
            false
        }
        None => false,
    })
}

/// A study whose attempt is interrupted by the desktop is run again as a new try of the same slot, the interrupted
/// try is kept as it was, and the campaign still decides every study and verifies independently.
#[test]
fn an_interrupted_attempt_is_retried_and_the_campaign_still_verifies() {
    INTERRUPT_AFTER.with(|left| left.set(Some(2)));
    let (root, results, mut driver, parent, campaign) =
        composed(Vec::new(), true, Some("c".repeat(64)), &six);
    let done = (0..40_000).any(|_| match driver.tick(&mut || Ok(())).unwrap() {
        Step::Done => true,
        stopped @ (Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_)) => {
            panic!(
                "stopped early: {stopped:?} after {:?}",
                driver.dispositions()
            )
        }
        _ => false,
    });
    assert!(done, "the campaign never finished");
    assert_eq!(
        INTERRUPT_AFTER.with(std::cell::Cell::get),
        None,
        "the interruption was injected"
    );
    let run = Finished {
        _root: root,
        results,
        driver,
        parent,
        campaign,
    };
    let all = run.driver.dispositions();
    assert!(all.iter().all(|d| d.result.is_some()), "{all:#?}");
    // The interrupted try is on disk beside its slot, under its own seal.
    let studies = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap()
    .join("studies");
    let kept = std::fs::read_dir(&studies)
        .unwrap()
        .flat_map(|study| std::fs::read_dir(study.unwrap().path().join("journal")).unwrap())
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".try0.json")
        })
        .count();
    assert_eq!(kept, 1);
    let verified = verify(&run);
    assert_eq!(verified.budget_problem, None);
    for child in &verified.children {
        assert_eq!(child.problem, None, "{}", child.study);
    }
}

#[path = "baseline_campaign_tight_tests.rs"]
mod tight;
