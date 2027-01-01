//! The six-arm campaign with Stutter's own monitor as a study. A stand-in session loop follows the switch between ticks,
//! as the resident session does between events.

use super::*;
use crate::{
    autotune::research::{
        ResearchFactor,
        child_verify::verify_children,
        driver::Step,
        monitor_switch::{FILE, SharedMonitorSwitch},
        native_settings::NativeValue,
        profile_mappings::Mappings,
    },
    session_events::MonitorEvent,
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
    campaign_of(ResearchFactor::StutterObservation)
}

fn campaign_of(factor: ResearchFactor) -> (Six, SharedMonitorSwitch) {
    let switch: SharedMonitorSwitch = Default::default();
    // With the resident observer, as the real funnel has: an off attempt leaves it nothing to window.
    let run = six_arm_campaign_of(
        Some(Default::default()),
        Some(switch.clone()),
        SETTINGS,
        |parent| parent.factors = vec![factor],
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
        let arm = switch.wanted_arm();
        let observed = switch.observed();
        if session != Session::Ignores {
            if wanted && !observed.off {
                switch.stopped();
            } else if !wanted && (observed.off || observed.arm != arm) {
                switch.restarted(arm);
            }
        }
        if !switch.observed().off || session == Session::Leaks {
            switch.interval();
            // A probe that is on delivers; one that leaks delivers whatever it was told.
            if switch
                .observed()
                .arm
                .is_some_and(|arm| arm.on || session == Session::Leaks)
            {
                switch.saw(&MonitorEvent::GpuEngineSample {
                    sample: Default::default(),
                });
            }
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
fn a_probe_study_restarts_the_monitor_per_side_and_qualifies_on_the_probe_s_own_events() {
    let (mut run, switch) = campaign_of(ResearchFactor::ObserveGpuSampling);
    assert!(drive(&mut run, &switch, Session::Follows, 40_000));
    assert_eq!(
        monitoring_study(&run),
        (Some(StudyResult::Qualified), String::new()),
        "{:?}",
        run.driver.dispositions()
    );
    // Back to the session's own configuration, never stopped for the study.
    let state = switch.lock().unwrap().observed();
    assert!(!state.off && state.probe_events > 0, "{state:?}");
    assert_eq!(switch.lock().unwrap().wanted_arm(), None);
    assert_eq!(problems(&run), 0);
}

#[test]
fn a_probe_that_delivers_while_off_proves_nothing() {
    let (mut run, switch) = campaign_of(ResearchFactor::ObserveGpuSampling);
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
fn a_probe_study_launches_nothing_while_the_monitor_has_not_taken_up_its_arm() {
    let (mut run, switch) = campaign_of(ResearchFactor::ObserveGpuSampling);
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    assert_eq!(monitoring_study(&run).0, None);
    assert!(
        switch.lock().unwrap().wanted_arm().is_some(),
        "still asking"
    );
}

#[test]
fn an_off_attempt_is_never_launched_while_the_monitor_still_runs() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    assert_eq!(monitoring_study(&run).0, None);
    assert!(switch.lock().unwrap().wanted_off(), "still asking");
}

#[test]
fn an_outstanding_or_unknown_worker_token_keeps_the_monitor_running() {
    for tokens in [Some(1), None] {
        WORKER_TOKENS.with(|now| now.set(tokens));
        let (mut run, switch) = campaign();
        assert!(
            !drive(&mut run, &switch, Session::Follows, 4_000),
            "{tokens:?}"
        );
        let switch = switch.lock().unwrap();
        assert!(!switch.wanted_off() && !switch.observed().off, "{tokens:?}");
        assert_eq!(monitoring_study(&run).0, None);
    }
    WORKER_TOKENS.with(|now| now.set(Some(0)));
}

#[test]
fn a_health_stop_is_acted_on_while_the_monitor_is_still_switching() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    assert!(switch.lock().unwrap().wanted_off(), "waiting for the stop");
    super::super::baseline_campaign::HEALTH_STOP.with(|stop| stop.set(true));
    let stopped = (0..5).any(|_| {
        matches!(
            run.driver.tick(&mut || Ok(())).unwrap(),
            Step::Stopped(_) | Step::Halted(_)
        )
    });
    super::super::baseline_campaign::HEALTH_STOP.with(|stop| stop.set(false));
    assert!(stopped, "{:?}", run.driver.dispositions());
    // A stopped study leaves nothing measured: the monitor is asked back and not left off.
    for _ in 0..5 {
        let _ = run.driver.tick(&mut || Ok(()));
    }
    assert!(
        !switch.lock().unwrap().wanted_off(),
        "the monitor was left wanted off after the study stopped"
    );
}

#[test]
fn a_study_that_runs_out_of_active_budget_asks_the_monitor_back() {
    let switch: SharedMonitorSwitch = Default::default();
    let mut run = six_arm_campaign_of(
        Some(Default::default()),
        Some(switch.clone()),
        SETTINGS,
        |parent| {
            parent.factors = vec![ResearchFactor::StutterObservation];
            parent.max_active_seconds = parent.max_attempt_seconds;
            parent.max_owned_pressure_seconds_per_study = 0;
        },
        |hook| hook,
    );
    let mut ended = false;
    for _ in 0..4_000 {
        let step = run.driver.tick(&mut || Ok(())).unwrap();
        ended |= matches!(
            step,
            Step::ActiveBudgetExhausted | Step::Done | Step::Expired
        );
        let mut switch = switch.lock().unwrap();
        let wanted = switch.wanted_off();
        if wanted != switch.observed().off {
            if wanted {
                switch.stopped();
            } else {
                switch.restarted(None);
            }
        }
        if !switch.observed().off {
            switch.interval();
        }
        if ended {
            break;
        }
    }
    assert!(ended, "{:?}", run.driver.dispositions());
    for _ in 0..5 {
        let _ = run.driver.tick(&mut || Ok(()));
    }
    assert!(!switch.lock().unwrap().wanted_off());
}

/// G3 exempts exactly the proven off attempts of a monitoring study that was permitted no action.
#[test]
fn only_proven_off_attempts_need_no_resident_observation() {
    use crate::autotune::research::{child_verify_rules::observable, monitor_switch};
    let (mut run, switch) = campaign();
    assert!(drive(&mut run, &switch, Session::Follows, 40_000));
    let results = run.results.path().to_path_buf();
    let uid = crate::syscall::geteuid();
    let verified = verify_children(&run.campaign, uid, &run.parent, &move |source| {
        results.join(source.dir_name())
    })
    .unwrap();
    let studies = File::from(
        crate::syscall::openat_dir_nofollow(std::os::fd::AsFd::as_fd(&run.campaign), "studies")
            .unwrap(),
    );
    let campaign = std::fs::read_link(format!(
        "/proc/self/fd/{}",
        std::os::fd::AsRawFd::as_raw_fd(&run.campaign)
    ))
    .unwrap();
    let child = verified
        .children
        .iter()
        .find(|child| {
            campaign
                .join("studies")
                .join(&child.study)
                .join(FILE)
                .exists()
        })
        .expect("the monitoring child");
    let all = &child.completed_processes;
    let needed = observable(&studies, &child.study, uid, all);
    assert!(!needed.is_empty() && needed.len() < all.len(), "{needed:?}");
    // Any other child needs every process observed.
    let other = verified
        .children
        .iter()
        .find(|other| other.study != child.study && !other.completed_processes.is_empty())
        .unwrap();
    assert_eq!(
        observable(&studies, &other.study, uid, &other.completed_processes).len(),
        other.completed_processes.len()
    );
    let dir = campaign.join("studies").join(&child.study);
    // A study that applied an action is not exempt.
    let receipts = dir.join("action-receipts.json");
    std::fs::write(&receipts, b"[]").unwrap();
    std::fs::set_permissions(&receipts, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        observable(&studies, &child.study, uid, all).len(),
        all.len()
    );
    std::fs::remove_file(&receipts).unwrap();
    // Nor is one whose record no longer proves the switch.
    let record = dir.join(monitor_switch::FILE);
    std::fs::set_permissions(&record, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::fs::write(&record, b"[]").unwrap();
    assert_eq!(
        observable(&studies, &child.study, uid, all).len(),
        all.len()
    );
}

#[test]
fn a_cancellation_while_the_monitor_is_wanted_off_asks_for_it_back() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    assert!(switch.lock().unwrap().wanted_off());
    run.driver.cancel();
    for _ in 0..5 {
        let _ = run.driver.tick(&mut || Ok(())).unwrap();
    }
    assert!(!switch.lock().unwrap().wanted_off());
}

/// One campaign holding both studies that switch something between attempts: the setting study's file and the
/// monitoring study's monitor change independently, each judged from its own record, and every child replays.
#[test]
fn a_setting_study_and_a_monitoring_study_compose_in_one_campaign() {
    use super::native_setting;
    let switch: SharedMonitorSwitch = Default::default();
    let mut known = Mappings::observe(native_setting::WITH_PRESETS.as_bytes()).unwrap();
    let selected =
        native_setting::WITH_PRESETS.replace(r#""Off","index":0"#, r#""FSR4","index":5"#);
    known
        .merge(&Mappings::observe(selected.as_bytes()).unwrap())
        .unwrap();
    let values = vec![NativeValue {
        factor: ResearchFactor::NativeUpscaler,
        value: "FSR4".to_owned(),
        mode: None,
    }];
    let authorized = values.clone();
    let mut run = six_arm_campaign_of(
        None,
        Some(switch.clone()),
        native_setting::WITH_PRESETS,
        move |parent| {
            parent.factors = vec![
                ResearchFactor::NativeUpscaler,
                ResearchFactor::StutterObservation,
            ];
            parent.native_values = authorized;
        },
        move |hook| hook.with_mappings(known).with_native_values(values),
    );
    assert!(drive(&mut run, &switch, Session::Follows, 60_000));
    let feature: Vec<_> = run
        .driver
        .dispositions()
        .into_iter()
        .filter(|d| matches!(d.stage, Stage::Feature(_)))
        .map(|d| (d.stage, d.result, d.reason.to_owned()))
        .collect();
    assert_eq!(feature.len(), 2, "{feature:?}");
    assert!(
        feature.iter().all(
            |(_, result, reason)| *result == Some(StudyResult::Qualified) && reason.is_empty()
        ),
        "{feature:?}"
    );
    assert_eq!(problems(&run), 0);
    let state = switch.lock().unwrap().observed();
    assert!(!state.off && state.restarts > 0, "{state:?}");
    // Every arm's settings are back to what they were.
    for source in SIX {
        let path = run
            .settings
            .path()
            .join(source.dir_name())
            .join("UserSettings.json");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            native_setting::WITH_PRESETS,
            "{source:?}"
        );
    }
}

/// Handing the monitor back never rewrites how the study ended: a cancelled study stays cancelled on every later tick and
/// is not credited as qualified, and a stopped one earns no qualification.
#[test]
fn restoring_the_monitor_on_cancel_does_not_turn_the_ending_into_a_success() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    run.driver.cancel();
    for _ in 0..5 {
        let step = run.driver.tick(&mut || Ok(())).unwrap();
        assert!(matches!(step, Step::Cancelled), "{step:?}");
    }
    assert!(!switch.lock().unwrap().wanted_off());
    assert_ne!(
        monitoring_study(&run).0,
        Some(StudyResult::Qualified),
        "a cancelled monitoring study was credited"
    );
}

#[test]
fn restoring_the_monitor_after_a_health_stop_keeps_the_stop_and_credits_nothing() {
    let (mut run, switch) = campaign();
    assert!(!drive(&mut run, &switch, Session::Ignores, 4_000));
    super::super::baseline_campaign::HEALTH_STOP.with(|stop| stop.set(true));
    let mut stopped = false;
    for _ in 0..5 {
        let step = run.driver.tick(&mut || Ok(())).unwrap();
        stopped |= matches!(step, Step::Stopped(FailureClass::Health));
    }
    super::super::baseline_campaign::HEALTH_STOP.with(|stop| stop.set(false));
    assert!(stopped, "the stop must be named a health stop");
    for _ in 0..5 {
        let _ = run.driver.tick(&mut || Ok(())).unwrap();
    }
    assert!(!switch.lock().unwrap().wanted_off());
    assert_eq!(monitoring_study(&run).0, Some(StudyResult::Failed));
}

/// DX-03: the monitor is only waited for when something would be launched into it.
#[test]
fn a_study_with_nothing_left_to_launch_does_not_wait_for_the_monitor() {
    let (mut run, switch) = campaign();
    let (mut held, mut settled, mut ended_while_down) = (0, 0, 0);
    for _ in 0..40_000 {
        let step = run.driver.tick(&mut || Ok(())).unwrap();
        let now_settled = run
            .driver
            .dispositions()
            .iter()
            .filter(|d| d.result.is_some())
            .count();
        if held > 0 && now_settled > settled {
            ended_while_down += 1;
            held = 0;
        }
        settled = now_settled;
        match step {
            Step::Done => break,
            // The monitor goes down after every attempt and stays down for a while.
            Step::Sealed(_) => held = 20,
            _ => {}
        }
        let mut switch = switch.lock().unwrap();
        if held > 0 {
            held -= 1;
            switch.stopped();
            continue;
        }
        if switch.wanted_off() != switch.observed().off {
            if switch.wanted_off() {
                switch.stopped();
            } else {
                switch.restarted(None);
            }
        }
        if !switch.observed().off {
            switch.interval();
        }
    }
    assert!(ended_while_down > 0, "{:?}", run.driver.dispositions());
}
