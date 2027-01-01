//! The session's side of a monitoring study with the real controller runtime: what it records, and that it never stops
//! the monitor while an action is held.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use super::*;
use crate::{
    autotune::{
        kept::KeptCandidateState,
        research::{
            monitor_probe::{ArmCell, MonitorProbe, ProbeArm},
            monitor_switch::SharedMonitorSwitch,
        },
        runtime::monitor_pause::{PausableMonitor, follow},
    },
    session_events::MonitorEvent,
};

type Task = JoinHandle<anyhow::Result<String>>;

/// Delivers one event, then waits to be stopped.
fn stand_in(events: mpsc::Sender<MonitorEvent>, stop: oneshot::Receiver<()>) -> Task {
    tokio::spawn(async move {
        events.send(MonitorEvent::Started).await.ok();
        let _ = stop.await;
        Ok("stopped".to_owned())
    })
}

fn runtime() -> AutotuneRuntime {
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(1234), None)
        .with_simulated_action_effects();
    config.history_log = None;
    AutotuneRuntime::new(config)
}

fn keep_an_action(runtime: &mut AutotuneRuntime) {
    let candidate = CandidateAction::fake(
        crate::actions::ActionId::new("fake-kept-while-monitoring".to_owned()),
        SafetyClass::ReversibleLowRisk,
    );
    let window = fake_live_experiment(candidate.clone()).baseline_score;
    runtime
        .controller
        .active_profile_state
        .record_kept_candidate(
            KeptCandidateState::new(
                ExperimentId::new("kept-while-monitoring"),
                candidate,
                window.clone(),
                window,
                RollbackToken::NiceRestore {
                    records: Vec::new(),
                },
                1,
                "kept",
            ),
            crate::autotune::comparison::ExperimentResult::Improved {
                improvement_percent: 50.0,
            },
        )
        .unwrap();
}

/// What the session loop does each turn, a few times over.
async fn turns<S>(
    monitor: &mut PausableMonitor<S>,
    switch: &SharedMonitorSwitch,
    running: &ArmCell,
    runtime: &mut AutotuneRuntime,
) where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    for _ in 0..20 {
        follow(monitor, Some(switch), running, runtime);
        let _ = tokio::time::timeout(Duration::from_millis(5), monitor.next()).await;
    }
    follow(monitor, Some(switch), running, runtime);
}

#[tokio::test]
async fn the_switch_is_told_off_once_ended_and_on_only_once_heard_from() {
    let (_external, external_rx) = oneshot::channel();
    let mut monitor = PausableMonitor::start(stand_in, external_rx);
    let mut runtime = runtime();
    let switch: SharedMonitorSwitch = Default::default();
    switch.lock().unwrap().want_off(true);
    follow(
        &mut monitor,
        Some(&switch),
        &Default::default(),
        &mut runtime,
    );
    assert!(!switch.lock().unwrap().observed().off, "asked, not ended");
    turns(&mut monitor, &switch, &Default::default(), &mut runtime).await;
    let state = switch.lock().unwrap().observed();
    assert!(state.off && state.restarts == 0, "{state:?}");

    switch.lock().unwrap().want_off(false);
    follow(
        &mut monitor,
        Some(&switch),
        &Default::default(),
        &mut runtime,
    );
    assert!(
        switch.lock().unwrap().observed().off,
        "started, not heard from"
    );
    turns(&mut monitor, &switch, &Default::default(), &mut runtime).await;
    let state = switch.lock().unwrap().observed();
    assert!(
        !state.off && state.restarts == 1 && !state.failed,
        "{state:?}"
    );
}

#[tokio::test]
async fn an_asked_probe_arm_restarts_the_monitor_with_it_and_releasing_it_restarts_the_base() {
    let (_external, external_rx) = oneshot::channel();
    let running = ArmCell::default();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (cell, starts) = (running.clone(), seen.clone());
    let mut monitor = PausableMonitor::start(
        move |events, stop| {
            starts.lock().unwrap().push(*cell.lock().unwrap());
            stand_in(events, stop)
        },
        external_rx,
    );
    let mut runtime = runtime();
    let switch: SharedMonitorSwitch = Default::default();
    let arm = Some(ProbeArm {
        probe: MonitorProbe::GpuSampling,
        on: false,
    });
    for (wanted, restarts) in [(arm, 1), (None, 2)] {
        switch.lock().unwrap().want_arm(wanted);
        for _ in 0..40 {
            follow(&mut monitor, Some(&switch), &running, &mut runtime);
            let _ = tokio::time::timeout(Duration::from_millis(5), monitor.next()).await;
        }
        let state = switch.lock().unwrap().observed();
        assert!(!state.off && !state.failed, "{state:?}");
        assert_eq!((state.arm, state.restarts), (wanted, restarts));
    }
    assert_eq!(*seen.lock().unwrap(), [None, arm, None]);
}

#[tokio::test]
async fn the_monitor_is_not_stopped_while_an_action_is_held() {
    let (_external, external_rx) = oneshot::channel();
    let mut monitor = PausableMonitor::start(stand_in, external_rx);
    let mut runtime = runtime();
    keep_an_action(&mut runtime);
    let switch: SharedMonitorSwitch = Default::default();
    switch.lock().unwrap().want_off(true);
    turns(&mut monitor, &switch, &Default::default(), &mut runtime).await;
    assert!(monitor.ready() && !switch.lock().unwrap().observed().off);
}
