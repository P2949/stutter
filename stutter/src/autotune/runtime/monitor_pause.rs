//! The controller's monitor task, which a monitoring study may stop and start again (`research::monitor_switch`). Each
//! running monitor has its own event channel and stop signal. Without a pause it behaves as the single monitor task it
//! replaces: the external stop is passed on to it, and the stream ends when the monitor ends.

use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::{
    autotune::{research::monitor_switch::SharedMonitorSwitch, runtime::AutotuneRuntime},
    session_events::MonitorEvent,
};

/// Bring the monitor to what a study asks (running when there is no study or switch) and record what was done. It is
/// never stopped while any action is applied or being tried: what holds one has to keep watching it.
pub(super) async fn follow<S>(
    monitor: &mut PausableMonitor<S>,
    switch: Option<&SharedMonitorSwitch>,
    runtime: &mut AutotuneRuntime,
) -> anyhow::Result<()>
where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    let lock = |switch: &SharedMonitorSwitch| {
        switch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .wanted_off()
    };
    let wanted_off = switch.is_some_and(lock);
    if wanted_off && !monitor.paused() {
        if runtime.holds_action() {
            return Ok(());
        }
        monitor.pause().await?;
        if let Some(Ok(mut switch)) = switch.map(|switch| switch.lock()) {
            switch.stopped();
        }
    } else if !wanted_off && monitor.paused() && monitor.resume() {
        runtime.monitor_restarted();
        if let Some(Ok(mut switch)) = switch.map(|switch| switch.lock()) {
            switch.restarted();
        }
    }
    Ok(())
}

type Task = JoinHandle<anyhow::Result<String>>;

struct Running {
    events: mpsc::Receiver<MonitorEvent>,
    stop: Option<oneshot::Sender<()>>,
    task: Task,
}

pub(super) struct PausableMonitor<S> {
    start: S,
    running: Option<Running>,
    external: Option<oneshot::Receiver<()>>,
    /// The session was told to stop: nothing is started again.
    stopping: bool,
}

impl<S> PausableMonitor<S>
where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    pub(super) fn start(start: S, external: oneshot::Receiver<()>) -> Self {
        let mut monitor = Self {
            start,
            running: None,
            external: Some(external),
            stopping: false,
        };
        monitor.resume();
        monitor
    }

    pub(super) fn paused(&self) -> bool {
        self.running.is_none()
    }

    /// Start a monitor again; nothing if one runs or the session is stopping.
    pub(super) fn resume(&mut self) -> bool {
        if self.running.is_some() || self.stopping {
            return false;
        }
        let (event_tx, events) = mpsc::channel(1024);
        let (stop, stop_rx) = oneshot::channel();
        self.running = Some(Running {
            events,
            stop: Some(stop),
            task: (self.start)(event_tx, stop_rx),
        });
        true
    }

    /// The next event; `None` ends the session. While paused only the external stop is waited for. Cancel safe.
    pub(super) async fn next(&mut self) -> Option<MonitorEvent> {
        loop {
            let stopped = async {
                match self.external.as_mut() {
                    Some(external) => {
                        let _ = external.await;
                    }
                    None => std::future::pending().await,
                }
            };
            match self.running.as_mut() {
                None if self.stopping => return None,
                None => stopped.await,
                Some(running) => tokio::select! {
                    event = running.events.recv() => return event,
                    () = stopped => {
                        if let Some(stop) = running.stop.take() {
                            let _ = stop.send(());
                        }
                    }
                },
            }
            self.external = None;
            self.stopping = true;
        }
    }

    /// Stop the running monitor and wait for it, so that its probes are detached when this returns. What it still had to
    /// say (including its end) is discarded: the session goes on.
    pub(super) async fn pause(&mut self) -> anyhow::Result<()> {
        let Some(mut running) = self.running.take() else {
            return Ok(());
        };
        if let Some(stop) = running.stop.take() {
            let _ = stop.send(());
        }
        while running.events.recv().await.is_some() {}
        running.task.await??;
        Ok(())
    }

    /// The session's end: the running monitor's own result, or that none was running.
    pub(super) async fn finish(self, failed: bool) -> anyhow::Result<String> {
        let Some(running) = self.running else {
            return Ok("monitor stopped while paused for a study".to_owned());
        };
        if failed {
            running.task.abort();
        }
        running.task.await.unwrap_or_else(|error| Err(error.into()))
    }
}

impl AutotuneRuntime {
    /// Whether any action is applied or being tried.
    pub(super) fn holds_action(&self) -> bool {
        self.has_active_experiment()
            || self.has_kept_actions()
            || self.controller_state().active_experiment.is_some()
    }

    /// A new monitor counts time and losses from its own start: nothing measured before it joins what follows.
    pub(super) fn monitor_restarted(&mut self) {
        self.clear_measurement_window();
        self.previous_drop_counters = Default::default();
        self.interval_anchor = None;
    }
}

#[cfg(test)]
#[path = "monitor_pause_tests.rs"]
mod tests;
