//! The session's side of a monitoring study with the real controller runtime: what it records, and that it never stops
//! the monitor while an action is held.

use std::time::Duration;

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use super::*;
use crate::{
    autotune::{
        kept::KeptCandidateState,
        research::monitor_switch::SharedMonitorSwitch,
        runtime::monitor_pause::{PausableMonitor, follow},
    },
    session_events::MonitorEvent,
};

type Task = JoinHandle<anyhow::Result<String>>;

/// Delivers one event, then waits to be stopped.
fn stand_in(events: mpsc::Sender<MonitorEvent>, stop: oneshot::Receiver<()>) -> Task {
    tokio::spawn(async move {
        events
            .send(MonitorEvent::Finished {
                reason: "stand-in".to_owned(),
            })
            .await
            .ok();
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
    runtime: &mut AutotuneRuntime,
) where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    for _ in 0..20 {
        follow(monitor, Some(switch), runtime);
        let _ = tokio::time::timeout(Duration::from_millis(5), monitor.next()).await;
    }
    follow(monitor, Some(switch), runtime);
}

#[tokio::test]
async fn the_switch_is_told_off_once_ended_and_on_only_once_heard_from() {
    let (_external, external_rx) = oneshot::channel();
    let mut monitor = PausableMonitor::start(stand_in, external_rx);
    let mut runtime = runtime();
    let switch: SharedMonitorSwitch = Default::default();
    switch.lock().unwrap().want_off(true);
    follow(&mut monitor, Some(&switch), &mut runtime);
    assert!(!switch.lock().unwrap().observed().off, "asked, not ended");
    turns(&mut monitor, &switch, &mut runtime).await;
    let state = switch.lock().unwrap().observed();
    assert!(state.off && state.restarts == 0, "{state:?}");

    switch.lock().unwrap().want_off(false);
    follow(&mut monitor, Some(&switch), &mut runtime);
    assert!(
        switch.lock().unwrap().observed().off,
        "started, not heard from"
    );
    turns(&mut monitor, &switch, &mut runtime).await;
    let state = switch.lock().unwrap().observed();
    assert!(
        !state.off && state.restarts == 1 && !state.failed,
        "{state:?}"
    );
}

#[tokio::test]
async fn the_monitor_is_not_stopped_while_an_action_is_held() {
    let (_external, external_rx) = oneshot::channel();
    let mut monitor = PausableMonitor::start(stand_in, external_rx);
    let mut runtime = runtime();
    keep_an_action(&mut runtime);
    let switch: SharedMonitorSwitch = Default::default();
    switch.lock().unwrap().want_off(true);
    turns(&mut monitor, &switch, &mut runtime).await;
    assert!(monitor.ready() && !switch.lock().unwrap().observed().off);
}
