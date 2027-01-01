//! The controller's monitor task, which a monitoring study may stop and start again (`research::monitor_switch`). Each
//! running monitor has its own event channel and stop signal. Nothing here blocks the controller loop: a stop is drained
//! as the loop polls, a restart is ready only once the new monitor reports that its providers are initialized, and both have a deadline. A stop or
//! restart that does not complete ends the session with an error, so its ordinary rollback, worker shutdown and campaign
//! recovery settle what is outstanding. Without a pause it behaves as the single monitor task it replaces.

use std::time::Duration;

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    autotune::{
        research::{
            cooldown_record::CooldownSnapshot, monitor_probe::ArmCell,
            monitor_switch::SharedMonitorSwitch,
        },
        runtime::AutotuneRuntime,
    },
    session_events::MonitorEvent,
};

type Task = JoinHandle<anyhow::Result<String>>;

/// How long a stopping monitor may take to end, and a started one to report itself initialized.
pub(super) const STOP_DEADLINE: Duration = Duration::from_secs(30);
pub(super) const START_DEADLINE: Duration = Duration::from_secs(60);

struct Live {
    events: mpsc::Receiver<MonitorEvent>,
    stop: Option<oneshot::Sender<()>>,
    task: Task,
}

enum State {
    Running(Live),
    /// Started again and not yet heard from.
    Starting(Live, Instant),
    /// Asked to stop; what it still says is discarded.
    Stopping(Live, Instant),
    Stopped,
    Failed(&'static str),
}

pub(super) struct PausableMonitor<S> {
    start: S,
    state: State,
    external: Option<oneshot::Receiver<()>>,
    /// The session was told to stop: nothing is started again.
    ending: bool,
    deadlines: (Duration, Duration),
    /// Monitors that were told to abort and have not yet been seen to end: kept, never detached, until the session's end.
    abandoned: Vec<Task>,
}

impl<S> PausableMonitor<S>
where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    pub(super) fn start(mut start: S, external: oneshot::Receiver<()>) -> Self {
        let state = State::Running(launch(&mut start));
        Self {
            start,
            state,
            external: Some(external),
            ending: false,
            deadlines: (STOP_DEADLINE, START_DEADLINE),
            abandoned: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn with_deadlines(mut self, stop: Duration, start: Duration) -> Self {
        self.deadlines = (stop, start);
        self
    }

    /// A monitor is running and has been heard from since any restart.
    pub(super) fn ready(&self) -> bool {
        matches!(self.state, State::Running(_))
    }

    /// The monitor has ended: its probes are detached.
    pub(super) fn stopped(&self) -> bool {
        matches!(self.state, State::Stopped)
    }

    pub(super) fn failed(&self) -> Option<&'static str> {
        match self.state {
            State::Failed(reason) => Some(reason),
            _ => None,
        }
    }

    /// Ask a ready monitor to stop; `next` carries the stop to its end.
    pub(super) fn begin_pause(&mut self) {
        if self.ending || !self.ready() {
            return;
        }
        if let State::Running(mut live) = std::mem::replace(&mut self.state, State::Stopped) {
            if let Some(stop) = live.stop.take() {
                let _ = stop.send(());
            }
            self.state = State::Stopping(live, Instant::now() + self.deadlines.0);
        }
    }

    /// Start a monitor again once the previous one has ended.
    pub(super) fn begin_resume(&mut self) -> bool {
        if self.ending || !self.stopped() {
            return false;
        }
        let live = launch(&mut self.start);
        self.state = State::Starting(live, Instant::now() + self.deadlines.1);
        true
    }

    fn fail(&mut self, reason: &'static str) {
        if let State::Running(live) | State::Starting(live, _) | State::Stopping(live, _) =
            std::mem::replace(&mut self.state, State::Failed(reason))
        {
            live.task.abort();
            self.abandoned.push(live.task);
        }
    }

    /// The next event; `None` ends the session. While stopping or stopped no event is delivered, and the caller's other
    /// work goes on. Cancel safe.
    pub(super) async fn next(&mut self) -> Option<MonitorEvent> {
        loop {
            let external = async {
                match self.external.as_mut() {
                    Some(external) => {
                        let _ = external.await;
                    }
                    None => std::future::pending().await,
                }
            };
            match &mut self.state {
                State::Failed(_) => return None,
                State::Stopped if self.ending => return None,
                State::Stopped => external.await,
                State::Running(live) => tokio::select! {
                    event = live.events.recv() => return event,
                    () = external => {}
                },
                State::Starting(live, deadline) => {
                    let deadline = *deadline;
                    tokio::select! {
                        event = live.events.recv() => {
                            let Some(event) = event else {
                                // Ending as asked is not a failed restart.
                                if self.ending {
                                    return None;
                                }
                                self.fail("MonitorRestartFailed");
                                return None;
                            };
                            // Only the monitor saying its providers are up is ready; anything it sent before that is discarded.
                            if !matches!(event, MonitorEvent::Started) {
                                continue;
                            }
                            if let State::Starting(live, _) =
                                std::mem::replace(&mut self.state, State::Stopped)
                            {
                                self.state = State::Running(live);
                            }
                            return Some(event);
                        }
                        () = tokio::time::sleep_until(deadline) => {
                            self.fail("MonitorRestartNotReady");
                            return None;
                        }
                        () = external => {}
                    }
                }
                State::Stopping(live, deadline) => {
                    let deadline = *deadline;
                    tokio::select! {
                        () = drain(live) => {
                            // The channel closing is not the task ending: the join is under the same deadline.
                            match tokio::time::timeout_at(deadline, &mut live.task).await {
                                Ok(Ok(Ok(_))) => self.state = State::Stopped,
                                Ok(_) => self.state = State::Failed("MonitorStopFailed"),
                                Err(_) => self.fail("MonitorStopTimedOut"),
                            }
                            // The caller records the stop before anything else is waited for.
                            if self.ending || self.failed().is_some() {
                                return None;
                            }
                            std::future::pending::<()>().await;
                        }
                        () = tokio::time::sleep_until(deadline) => {
                            self.fail("MonitorStopTimedOut");
                            return None;
                        }
                        () = external => {}
                    }
                }
            }
            // Only the external stop reaches here.
            self.external = None;
            self.ending = true;
            if let State::Running(live) | State::Starting(live, _) = &mut self.state
                && let Some(stop) = live.stop.take()
            {
                let _ = stop.send(());
            }
        }
    }

    /// The session's end: the running monitor's own result, that none was running, or why a switch failed.
    pub(super) async fn finish(self, abort: bool) -> anyhow::Result<String> {
        let limit = self.deadlines.0;
        // Every monitor this session aborted is seen to end before the session does.
        let mut unsettled = false;
        for task in self.abandoned {
            unsettled |= settle(task, limit).await.is_none();
        }
        let live = match self.state {
            State::Failed(reason) => anyhow::bail!(reason),
            State::Stopped if unsettled => anyhow::bail!("MonitorStopTimedOut"),
            State::Stopped => return Ok("monitor stopped while paused for a study".to_owned()),
            State::Running(live) => live,
            // A monitor still starting or stopping is settled under the very policy of a running one: it is told to stop,
            // awaited, aborted if it will not end, and awaited again. Its handle is never merely dropped, which would
            // detach a task still running and let the session look released.
            State::Starting(mut live, _) | State::Stopping(mut live, _) => {
                if let Some(stop) = live.stop.take() {
                    let _ = stop.send(());
                }
                live
            }
        };
        if abort {
            live.task.abort();
        }
        match settle(live.task, limit).await {
            Some(result) if !unsettled => result,
            _ => anyhow::bail!("MonitorStopTimedOut"),
        }
    }
}

/// Wait for a monitor task to end within `limit`; a task that does not is aborted and given the same time again, and
/// `None` says it is still not known to have ended. Its result is the monitor's own.
async fn settle(mut task: Task, limit: Duration) -> Option<anyhow::Result<String>> {
    if let Ok(joined) = tokio::time::timeout(limit, &mut task).await {
        return Some(joined.unwrap_or_else(|error| Err(error.into())));
    }
    task.abort();
    tokio::time::timeout(limit, task)
        .await
        .ok()
        .map(|joined| joined.unwrap_or_else(|error| Err(error.into())))
}

fn launch<S>(start: &mut S) -> Live
where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    let (event_tx, events) = mpsc::channel(1024);
    let (stop, stop_rx) = oneshot::channel();
    Live {
        events,
        stop: Some(stop),
        task: start(event_tx, stop_rx),
    }
}

async fn drain(live: &mut Live) {
    while live.events.recv().await.is_some() {}
}

/// Move the monitor towards what a study asks (running when there is no study or switch) and record only what has
/// happened. It is never stopped while any action is applied or being tried: what holds one has to keep watching it.
pub(super) fn follow<S>(
    monitor: &mut PausableMonitor<S>,
    switch: Option<&SharedMonitorSwitch>,
    running: &ArmCell,
    runtime: &mut AutotuneRuntime,
) where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    let mut switch = switch.map(|switch| {
        switch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    let wanted_off = switch.as_ref().is_some_and(|switch| switch.wanted_off());
    if monitor.failed().is_some() {
        if let Some(switch) = switch.as_mut() {
            switch.failed();
        }
        return;
    }
    let wanted_arm = switch.as_ref().and_then(|switch| switch.wanted_arm());
    let mut armed = running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if monitor.stopped() {
        if let Some(switch) = switch.as_mut()
            && !switch.observed().off
        {
            switch.stopped();
        }
        if !wanted_off {
            // The start closure reads the cell.
            *armed = wanted_arm;
            drop(armed);
            if monitor.begin_resume() {
                runtime.monitor_restarted();
            }
        }
    } else if monitor.ready() {
        if wanted_off || *armed != wanted_arm {
            if !runtime.holds_action() {
                monitor.begin_pause();
            }
        } else if let Some(switch) = switch.as_mut()
            && switch.observed().off
        {
            switch.restarted(*armed);
        }
    }
}

impl AutotuneRuntime {
    /// Whether any action is applied or being tried.
    pub(super) fn holds_action(&self) -> bool {
        self.has_active_experiment()
            || self.has_kept_actions()
            || self.controller_state().active_experiment.is_some()
    }

    pub(super) fn cooldown_snapshot(&self) -> CooldownSnapshot {
        CooldownSnapshot::of(
            self.controller.state.cooldown_until_unix_nanos,
            &self.controller.state.candidate_memory,
            crate::audit::unix_nanos_now(),
        )
    }

    /// A new monitor counts time and losses from its own start: nothing measured before it joins what follows.
    pub(super) fn monitor_restarted(&mut self) {
        self.clear_measurement_window();
        self.previous_drop_counters = Default::default();
        self.interval_anchor = None;
        // Frames are stated against a monitor clock only once the restarted monitor states it again.
        self.monitor_anchor = None;
        self.frame_generation = self.frame_generation.wrapping_add(1);
        self.clock_generation = self.clock_generation.wrapping_add(1);
    }
}

#[cfg(test)]
#[path = "monitor_pause_tests.rs"]
mod tests;
