use super::*;

#[test]
fn an_abort_whose_settlement_is_unproven_keeps_the_running_attempt_owned() {
    let mut host = Host::finishing();
    host.abort_fails = true;
    let (_root, mut runner, study, _) = attempts(host);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    assert!(runner.has_running());
    assert_eq!(runner.abort(), Err("SettlementUnproven"));
    // The driver that owns the unsettled attempt is not dropped: a failed settlement stays visible.
    assert!(runner.has_running());
}

#[test]
fn a_proven_abort_releases_the_running_attempt() {
    let (root, mut runner, study, _) = attempts(Host::finishing());
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    assert_eq!(runner.abort(), Ok(()));
    assert!(!runner.has_running());
    let seal = root
        .path()
        .join("studies")
        .join(&study.study_sha256[..16])
        .join("journal/0000.json");
    assert!(
        seal.is_file(),
        "an active attempt is durably sealed before release"
    );
}

#[test]
fn abort_outcome_retries_pending_settlement_on_the_next_tick() {
    use crate::autotune::research::{steam_host::StopStep, study_executor::StudyAttempts as _};

    let mut host = Host::finishing();
    host.abort_steps = VecDeque::from([StopStep::Pending, StopStep::Settled]);
    let (root, mut runner, study, _) = attempts(host);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    assert_eq!(runner.abort_outcome(&study), Err("SettlementPending"));
    assert!(
        runner.has_running(),
        "pending settlement retains the driver"
    );
    let settled = runner.abort_outcome(&study).unwrap();
    assert!(settled.is_some());
    assert!(!runner.has_running());
    assert!(
        root.path()
            .join("studies")
            .join(&study.study_sha256[..16])
            .join("journal/0000.json")
            .is_file()
    );
}

/// A study cut short keeps the class of what ended it (DX-11).
#[test]
fn a_study_cut_short_by_a_health_halt_keeps_that_failure_class() {
    use crate::autotune::research::{
        driver::{FailureClass, Progress},
        study_executor::StudyAttempts as _,
    };

    let mut host = Host::finishing();
    // The launching tick does not poll, so the reset is what the abort's own tick finds.
    host.polls = VecDeque::from([Progress::Failed {
        class: FailureClass::Health,
        code: "GpuReset".into(),
    }]);
    let (_root, mut runner, study, _) = attempts(host);
    assert_eq!(runner.poll(&study, 100).unwrap(), None);
    let outcome = runner.abort_outcome(&study).unwrap().unwrap();
    assert_eq!(outcome.terminal_failure, Some(FailureClass::Health));
    assert!(outcome.health_halt);
}

/// A monitor that never comes back holds the next launch, but not a schedule with nothing left to launch (DX-03).
#[test]
fn a_finished_schedule_does_not_wait_for_a_monitor_that_stays_stopped() {
    use crate::autotune::research::monitor_switch::SharedMonitorSwitch;

    let sealed = |root: &std::path::Path, study: &str| {
        std::fs::read_dir(root.join("studies").join(study).join("journal")).map_or(0, |entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
                .count()
        })
    };
    // How many attempts the schedule seals, from a run with no monitor.
    let (root, mut runner, study, _) = attempts(Host::finishing());
    while runner.poll(&study, 100).unwrap().is_none() {}
    let scheduled = sealed(root.path(), &study.study_sha256[..16]);
    assert!(scheduled > 0);

    let switch: SharedMonitorSwitch = Default::default();
    let (root, runner, study, _) = attempts(Host::finishing());
    let mut runner = runner.with_monitor_switch(switch.clone(), Box::new(|| Some(0)));
    while sealed(root.path(), &study.study_sha256[..16]) < scheduled {
        assert_eq!(runner.poll(&study, 100).unwrap(), None);
    }
    switch.lock().unwrap().stopped();
    let ended = (0..5).any(|_| runner.poll(&study, 100).unwrap().is_some());
    assert!(ended, "the finished study waited for the monitor");
}

#[test]
fn an_ambiguous_sent_launch_cannot_be_released_by_a_successful_noop_host_abort() {
    let mut host = Host::finishing();
    host.launch_unresolved = true;
    let (root, mut runner, study, _) = attempts(host);
    let error = runner.poll(&study, 100).unwrap_err();
    assert!(
        error
            .downcast_ref::<crate::autotune::research::driver::LaunchUnresolved>()
            .is_some()
    );
    assert_eq!(runner.abort(), Err("SettlementUnproven"));
    assert!(runner.has_running());
    assert!(
        !root
            .path()
            .join("studies")
            .join(&study.study_sha256[..16])
            .join("journal/0000.json")
            .exists()
    );
}

#[test]
fn a_study_over_incomparable_prefixes_is_refused_before_anything_is_created() {
    let mut host = Host::finishing();
    host.prefix_refusal = Some("PrefixMixedColdAndWarm");
    let (root, mut runner, study, _) = attempts(host);
    let error = runner.poll(&study, 100).unwrap_err().to_string();
    assert!(error.contains("PrefixMixedColdAndWarm"), "{error}");
    assert!(!root.path().join("studies").exists(), "nothing was created");
    assert!(!runner.has_running());
}

/// With no attempt driver running (nothing was started by the study) the host is still asked to stop: a host that
/// proves settlement releases nothing, and one that cannot never reports a settled stop.
#[test]
fn an_abort_with_no_running_attempt_still_asks_the_host_and_never_reports_an_unproven_stop_as_settled()
 {
    let (_root, mut idle, _study, _) = attempts(Host::finishing());
    assert!(!idle.has_running());
    assert_eq!(idle.abort(), Ok(()));
    let mut host = Host::finishing();
    host.abort_fails = true;
    let (_root, mut stuck, _study, _) = attempts(host);
    assert!(!stuck.has_running());
    assert_eq!(stuck.abort(), Err("SettlementUnproven"));
    // The same two branches through `abort_outcome`, which the executor calls when an attempt errors.
    use crate::autotune::research::study_executor::StudyAttempts as _;
    let (_root, mut idle, study, _) = attempts(Host::finishing());
    assert_eq!(idle.abort_outcome(&study), Ok(None));
    let mut host = Host::finishing();
    host.abort_fails = true;
    let (_root, mut stuck, study, _) = attempts(host);
    assert_eq!(stuck.abort_outcome(&study), Err("SettlementUnproven"));
}

#[path = "driver_attempts_slot_tests.rs"]
mod slot;
