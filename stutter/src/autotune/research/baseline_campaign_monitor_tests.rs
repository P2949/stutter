//! The six-arm campaign with Stutter's own monitor as a study. A stand-in session loop follows the switch between ticks,
//! as the resident session does between events.

use super::*;
use crate::autotune::research::{
    ResearchFactor,
    child_verify::verify_children,
    driver::Step,
    monitor_switch::{FILE, SharedMonitorSwitch},
};

#[derive(Clone, Copy, PartialEq)]
enum Session {
    /// Stops and restarts the monitor as asked; a stopped monitor delivers nothing.
    Follows,
    /// Says it stopped the monitor, but intervals keep arriving.
    Leaks,
    /// Never stops it.
    Ignores,
}

fn campaign() -> (Six, SharedMonitorSwitch) {
    let switch: SharedMonitorSwitch = Default::default();
    // With the resident observer, as the real funnel has: an off attempt leaves it nothing to window.
    let run = six_arm_campaign_of(
        Some(Default::default()),
        Some(switch.clone()),
        SETTINGS,
        |parent| parent.factors = vec![ResearchFactor::StutterObservation],
        |hook| hook,
    );
    (run, switch)
}

/// Tick until done (or the bound), the stand-in session acting after each tick. Returns whether it ended.
fn drive(run: &mut Six, switch: &SharedMonitorSwitch, session: Session, ticks: u32) -> bool {
    for _ in 0..ticks {
        match run.driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => return true,
            Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_) => panic!("stopped"),
            _ => {}
        }
        let mut switch = switch.lock().unwrap();
        let wanted = switch.wanted_off();
        if session != Session::Ignores && wanted != switch.observed().off {
            if wanted {
                switch.stopped();
            } else {
                switch.restarted();
            }
        }
        if !switch.observed().off || session == Session::Leaks {
            switch.interval();
        }
    }
    false
}

fn monitoring_study(run: &Six) -> (Option<StudyResult>, String) {
    let disposition = run
        .driver
        .dispositions()
        .into_iter()
        .find(|d| matches!(d.stage, Stage::Feature(_)))
        .expect("a monitoring study");
    (disposition.result, disposition.reason.to_owned())
}

fn problems(run: &Six) -> usize {
    let results = run.results.path().to_path_buf();
    verify_children(
        &run.campaign,
        crate::syscall::geteuid(),
        &run.parent,
        &move |source| results.join(source.dir_name()),
    )
    .unwrap()
    .children
    .iter()
    .filter(|child| child.problem.is_some())
    .count()
}

#[test]
fn the_monitoring_study_runs_its_off_side_with_the_monitor_stopped_and_replays_from_its_record() {
    let (mut run, switch) = campaign();
    assert!(drive(&mut run, &switch, Session::Follows, 40_000));
    assert_eq!(
        monitoring_study(&run),
        (Some(StudyResult::Qualified), String::new()),
        "{:?}",
        run.driver.dispositions()
    );
    // The monitor is left running, and was stopped and restarted for the off attempts.
    let state = switch.lock().unwrap().observed();
    assert!(!state.off && state.restarts > 0, "{state:?}");
    assert_eq!(problems(&run), 0);
    // A record that no longer says what happened contradicts the qualified study.
    let campaign = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let record = std::fs::read_dir(campaign.join("studies"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path().join(FILE))
        .find(|path| path.exists())
        .expect("one study keeps a record");
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&record, b"[]").unwrap();
    assert_eq!(problems(&run), 1);
}

#[test]
fn intervals_arriving_while_the_monitor_is_said_to_be_stopped_prove_nothing() {
    let (mut run, switch) = campaign();
    assert!(drive(&mut run, &switch, Session::Leaks, 40_000));
    assert_eq!(
        monitoring_study(&run),
        (
            Some(StudyResult::Unqualified),
            "FeatureActivationUnproven".to_owned()
        )
    );
}

#[test]
fn an_off_attempt_is_never_launched_while_the_monitor_still_runs() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    assert_eq!(monitoring_study(&run).0, None);
    assert!(switch.lock().unwrap().wanted_off(), "still asking");
}
