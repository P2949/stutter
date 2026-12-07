use super::*;
use crate::autotune::research::{
    child_study::StudyResult,
    funnel_driver::FunnelDriver,
    study_executor::{ProfileFailure, ProfileHook},
};

/// No graphics settings are touched: the funnel's profile boundary is exercised elsewhere.
struct NoProfiles;
impl ProfileHook for NoProfiles {
    fn apply(
        &mut self,
        _: crate::autotune::research::child_study::Profile,
    ) -> Result<bool, ProfileFailure> {
        Ok(false)
    }
    fn recover(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
    fn restore(&mut self) -> Result<(), &'static str> {
        Ok(())
    }
}

fn no_blocker(_: &ChildStudy) -> Option<&'static str> {
    None
}

pub(super) fn funnel(
    host: Host,
    clock_offset: u64,
) -> (tempfile::TempDir, FunnelDriver, ResearchIntentV1) {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let campaign = File::open(root.path()).unwrap();
    let parent = parent();
    let mut now = parent.issued_unix_seconds + clock_offset;
    let attempts = DriverStudyAttempts::new(
        campaign.try_clone().unwrap(),
        parent.clone(),
        Box::new(host),
        Box::new(move || {
            now += 1;
            now
        }),
        Box::new(|| Ok(())),
        Box::new(|_| std::path::PathBuf::from("/nonexistent")),
        Box::new(|study| Ok(inputs_for(study))),
    );
    let driver = FunnelDriver::new(
        &campaign,
        &parent,
        Box::new(NoProfiles),
        attempts,
        no_blocker,
        Default::default(),
    )
    .unwrap();
    (root, driver, parent)
}
#[test]
fn the_funnel_is_driven_one_tick_at_a_time_through_the_lease_visible_driver_steps() {
    let (_root, mut driver, _) = funnel(Host::finishing(), 1);
    let mut fenced = 0;
    let mut steps = Vec::new();
    for _ in 0..400 {
        let step = driver
            .tick(&mut || {
                fenced += 1;
                Ok(())
            })
            .unwrap();
        let done = step == Step::Done;
        steps.push(step);
        if done {
            break;
        }
    }
    assert_eq!(
        steps.last(),
        Some(&Step::Done),
        "the funnel ends only when every study is decided"
    );
    // The lease-visible steps of the inner driver come through, once per attempt.
    assert!(steps.iter().any(|s| matches!(s, Step::Running(_))));
    assert!(steps.iter().any(|s| matches!(s, Step::Sealed(_))));
    // A study's own completion is never the campaign's: only one Done, and it is the last.
    assert_eq!(steps.iter().filter(|s| **s == Step::Done).count(), 1);
    // The fake host seals no native results, so the screens cannot qualify and everything that
    // depends on them is blocked: every study is decided, none qualified.
    let all = driver.dispositions();
    assert!(all.iter().all(|d| d.result.is_some()));
    assert!(all.iter().all(|d| d.result != Some(StudyResult::Qualified)));
    // Launches happened only for the two screens (2 attempts each).
    assert_eq!(fenced, 4);
}

#[test]
fn a_health_stop_halts_the_funnel_before_any_launch() {
    let mut host = Host::finishing();
    host.health = true;
    let (_root, mut driver, _) = funnel(host, 1);
    let step = driver.tick(&mut || Ok(())).unwrap();
    assert_eq!(step, Step::Stopped(FailureClass::Health));
    assert!(driver.dispositions().iter().all(|d| d.result.is_none()));
}

#[test]
fn a_cancel_records_the_interrupted_child_and_leaves_later_studies_undecided() {
    let (root, mut driver, parent) = funnel(Host::finishing(), 1);
    assert!(matches!(
        driver.tick(&mut || Ok(())).unwrap(),
        Step::Waiting | Step::Running(_)
    ));
    driver.cancel();
    assert_eq!(driver.tick(&mut || Ok(())).unwrap(), Step::Cancelled);
    let dispositions = driver.dispositions();
    assert_eq!(
        dispositions
            .iter()
            .filter(|d| d.result == Some(StudyResult::Failed))
            .count(),
        1
    );
    assert_eq!(
        dispositions.iter().filter(|d| d.result.is_some()).count(),
        1
    );
    let failed = dispositions
        .iter()
        .find(|d| d.result == Some(StudyResult::Failed))
        .unwrap();
    let study = root.path().join("studies").join(&failed.study_sha256[..16]);
    assert!(study.join("report.json").is_file());
    assert!(study.join("budget.json").is_file());
    // Shutdown after a cancel has nothing left to settle, and releases the ledger lock.
    assert_eq!(driver.shutdown(), Ok(()));
    drop(driver);
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(study.join("report.json")).unwrap()).unwrap();
    let counts = crate::autotune::research::child_ledger::read_attempt_counts(
        &File::open(root.path()).unwrap(),
        parent.uid,
        &parent,
    )
    .unwrap();
    assert_eq!(
        u64::from(counts[&failed.study_sha256]),
        report["attempts_sealed"].as_u64().unwrap()
    );
    let verified = crate::autotune::research::child_verify::verify_children(
        &File::open(root.path()).unwrap(),
        parent.uid,
        &parent,
        &|_| std::path::PathBuf::from("/nonexistent"),
    )
    .unwrap();
    assert_eq!(verified.children.len(), 1);
    assert!(
        verified.children[0].reconstruction,
        "{:?}",
        verified.children[0].problem
    );
}

#[test]
fn a_campaign_deadline_inside_a_study_ends_the_campaign_not_just_the_study() {
    let parent = parent();
    let late = parent.deadline_unix_seconds - parent.issued_unix_seconds + 5;
    let (_root, mut driver, _) = funnel(Host::finishing(), late);
    let mut ended = None;
    for _ in 0..50 {
        let step = driver.tick(&mut || Ok(())).unwrap();
        if matches!(
            step,
            Step::Expired | Step::ActiveBudgetExhausted | Step::Done
        ) {
            ended = Some(step);
            break;
        }
    }
    assert!(
        matches!(ended, Some(Step::Expired | Step::ActiveBudgetExhausted)),
        "{ended:?}"
    );
}

#[test]
fn a_refusing_fence_stops_the_launch_and_halts_the_funnel_with_the_study_recorded_failed() {
    let host = Host::finishing();
    let (_root, mut driver, _) = funnel(host, 1);
    let mut step = Step::Waiting;
    for _ in 0..5 {
        step = driver
            .tick(&mut || anyhow::bail!("lease is not launching"))
            .unwrap();
        if step != Step::Waiting {
            break;
        }
    }
    // The runner records the failed executor and halts; nothing else may run.
    assert_eq!(step, Step::Halted("ExecutorError"));
    let first = &driver.dispositions()[0];
    assert_eq!(first.result, Some(StudyResult::Failed));
    assert_eq!(first.reason, "ExecutorError");
    assert!(
        driver.dispositions()[1..]
            .iter()
            .all(|d| d.result.is_none())
    );
}
