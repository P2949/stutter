//! Passive Wayland idle observation for an admitted desktop research campaign.
//!
//! This signal is not launch authorization: foreground ownership, Steam, session and attempt
//! safety still require independent checks. No input contents or window titles are collected.
mod connect;
pub(crate) mod outputs;
mod protocol;

use serde::Serialize;
use tokio::sync::{mpsc, watch};

/// Owns the passive observer. A missing, stopped, or stale observer is always unknown.
pub(crate) struct DesktopIdleMonitor {
    target: Option<(u32, String, String)>,
    latest: std::sync::Arc<std::sync::Mutex<Option<(std::time::Instant, DesktopIdleObservation)>>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl DesktopIdleMonitor {
    pub(crate) fn new() -> Self {
        Self {
            target: None,
            latest: std::sync::Arc::new(std::sync::Mutex::new(None)),
            task: None,
        }
    }

    pub(crate) fn set_target(&mut self, target: Option<(u32, String, String)>) {
        if self.target == target {
            return;
        }
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.latest = std::sync::Arc::new(std::sync::Mutex::new(None));
        self.target = target.clone();
        if let Some((uid, session, _intent_digest)) = target {
            let latest = self.latest.clone();
            self.task = Some(tokio::spawn(async move {
                loop {
                    let (tx, mut rx) = mpsc::channel(8);
                    let (_stop, stop_rx) = watch::channel(false);
                    let observer = observe(uid, session.clone(), 60_000, tx, stop_rx);
                    tokio::pin!(observer);
                    loop {
                        tokio::select! {
                            _ = &mut observer => break,
                            value = rx.recv() => match value {
                                Some(value) => if let Ok(mut last) = latest.lock() {
                                    record(&mut last, value);
                                } else { return; },
                                None => break,
                            },
                        }
                    }
                    if let Ok(mut last) = latest.lock() {
                        // What the observer sent as it ended is still queued.
                        while let Ok(value) = rx.try_recv() {
                            record(&mut last, value);
                        }
                        withdraw(&mut last);
                    } else {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                }
            }));
        }
    }

    /// Reads the latest observation when asked, without waiting for the next tick: the campaign's own idle conditions,
    /// still fresh and still idle.
    pub(crate) fn recheck(&self) -> super::driver::IdleRecheck {
        let latest = self.latest.clone();
        std::sync::Arc::new(move || {
            latest
                .lock()
                .ok()
                .and_then(|last| *last)
                .is_some_and(|(at, seen)| {
                    // The observer reports at least every second, and at once on resumed input.
                    at.elapsed() <= std::time::Duration::from_secs(2)
                        && seen
                            == DesktopIdleObservation::Monitoring {
                                inhibitor_idle: true,
                                input_idle: true,
                            }
                })
        })
    }

    pub(crate) fn observation(&self) -> (std::time::Instant, DesktopIdleObservation) {
        self.latest
            .lock()
            .ok()
            .and_then(|last| *last)
            // A lost compositor does not age into mere silence: it holds until a new one is observed.
            .filter(|(time, seen)| {
                *seen == DesktopIdleObservation::CompositorLost
                    || time.elapsed() <= std::time::Duration::from_secs(3)
            })
            .unwrap_or_else(|| (std::time::Instant::now(), DesktopIdleObservation::Unknown))
    }
}

impl Drop for DesktopIdleMonitor {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DesktopIdleObservation {
    Unknown,
    Monitoring {
        inhibitor_idle: bool,
        input_idle: bool,
    },
    /// The observed compositor's connection broke or its process went away: a crash, not the user.
    CompositorLost,
}

type Reading = Option<(std::time::Instant, DesktopIdleObservation)>;

/// A connection that broke while someone was at the keyboard is their own logout or shutdown, or an interruption
/// already: only a loss seen while no one had touched the machine is the compositor's own failure.
fn record(last: &mut Reading, value: DesktopIdleObservation) {
    use DesktopIdleObservation::{CompositorLost, Monitoring, Unknown};
    let unattended = matches!(
        last,
        Some((
            _,
            Monitoring {
                input_idle: true,
                ..
            } | CompositorLost
        ))
    );
    let value = if value == CompositorLost && !unattended {
        Unknown
    } else {
        value
    };
    *last = Some((std::time::Instant::now(), value));
}

/// What stays on record after an observer ends: only a lost compositor, never an old idle reading. A later attempt to
/// reconnect that observes nothing leaves it in place.
fn withdraw(last: &mut Reading) {
    if !matches!(last, Some((_, DesktopIdleObservation::CompositorLost))) {
        *last = None;
    }
}

/// Whether the error is the socket to the compositor failing (end of file, broken pipe), not the protocol's content.
fn connection_broke(error: &anyhow::Error) -> bool {
    use wayland_client::{DispatchError, backend::WaylandError};
    matches!(
        error.downcast_ref::<WaylandError>(),
        Some(WaylandError::Io(_))
    ) || matches!(
        error.downcast_ref::<DispatchError>(),
        Some(DispatchError::Backend(WaylandError::Io(_)))
    )
}

/// Observe one independently authenticated compositor in the active local graphical session.
/// Dropping the future closes the connection. Any error withdraws the signal.
pub(crate) async fn observe(
    uid: u32,
    session: String,
    idle_millis: u32,
    updates: mpsc::Sender<DesktopIdleObservation>,
    stop: watch::Receiver<bool>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        (1_000..=600_000).contains(&idle_millis),
        "invalid idle interval"
    );
    let compositor = connect::active_compositor(uid, &session).await?;
    let stream = compositor.stream.try_clone()?;
    let observer = protocol::observe(stream, idle_millis, updates.clone(), stop);
    tokio::pin!(observer);
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;
    let (ended, connection_broke) = loop {
        tokio::select! {
            result = &mut observer => {
                // A seat that loses its devices or an unexpected event also ends the protocol, with the compositor fine.
                let broke = result.as_ref().is_err_and(connection_broke);
                break (result, broke);
            }
            _ = interval.tick() => {
                let checked = tokio::time::timeout(std::time::Duration::from_secs(3), compositor.revalidate(uid, &session)).await;
                if let Err(error) = checked.map_err(anyhow::Error::from).and_then(|result| result) {
                    break (Err(error), false);
                }
            }
        }
    };
    if connection_broke || !compositor.alive() {
        let _ = updates.send(DesktopIdleObservation::CompositorLost).await;
    }
    ended
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_compositor_is_kept_and_does_not_age_away_while_idle_readings_are_withdrawn() {
        use DesktopIdleObservation::{CompositorLost, Monitoring, Unknown};
        let reading = |input_idle| Monitoring {
            inhibitor_idle: true,
            input_idle,
        };
        let after = |before: Option<DesktopIdleObservation>| {
            let mut last = before.map(|value| (std::time::Instant::now(), value));
            record(&mut last, CompositorLost);
            withdraw(&mut last);
            // A reconnection that fails without a reading erases nothing.
            withdraw(&mut last);
            last.map(|(_, value)| value)
        };
        assert_eq!(after(Some(reading(true))), Some(CompositorLost));
        // With someone at the machine, or before anything was observed, it is not called a crash.
        assert_eq!(after(Some(reading(false))), None);
        assert_eq!(after(Some(Unknown)), None);
        assert_eq!(after(None), None);
        let mut idle = Some((std::time::Instant::now(), reading(true)));
        withdraw(&mut idle);
        assert!(idle.is_none());
        assert!(!connection_broke(&anyhow::anyhow!("idle seat unavailable")));
        let pipe = std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        assert!(connection_broke(
            &wayland_client::backend::WaylandError::Io(pipe).into()
        ));
        let monitor = DesktopIdleMonitor::new();
        let old = std::time::Instant::now() - std::time::Duration::from_secs(60);
        *monitor.latest.lock().unwrap() = Some((old, CompositorLost));
        assert_eq!(monitor.observation().1, CompositorLost);
        assert!(!(monitor.recheck())());
    }

    #[test]
    fn missing_and_stale_observations_are_unknown() {
        let monitor = DesktopIdleMonitor::new();
        assert_eq!(monitor.observation().1, DesktopIdleObservation::Unknown);
        let sample = DesktopIdleObservation::Monitoring {
            inhibitor_idle: true,
            input_idle: true,
        };
        let sampled_at = std::time::Instant::now();
        *monitor.latest.lock().unwrap() = Some((sampled_at, sample));
        assert_eq!(monitor.observation(), (sampled_at, sample));
        *monitor.latest.lock().unwrap() = Some((
            std::time::Instant::now() - std::time::Duration::from_secs(4),
            sample,
        ));
        assert_eq!(monitor.observation().1, DesktopIdleObservation::Unknown);
    }

    #[test]
    fn the_recheck_sees_input_that_resumed_after_the_captured_reading() {
        let monitor = DesktopIdleMonitor::new();
        let recheck = monitor.recheck();
        assert!(!recheck(), "no observation is not idle");
        let at = |input_idle| {
            Some((
                std::time::Instant::now(),
                DesktopIdleObservation::Monitoring {
                    inhibitor_idle: true,
                    input_idle,
                },
            ))
        };
        *monitor.latest.lock().unwrap() = at(true);
        assert!(recheck());
        *monitor.latest.lock().unwrap() = at(false);
        assert!(!recheck());
    }

    #[tokio::test]
    #[ignore = "requires the current user's active Hyprland Wayland session"]
    async fn observes_current_session_without_input_injection() {
        let uid = crate::syscall::geteuid();
        let session = super::super::host::active_wayland_session(uid).expect("active session");
        let (updates, mut received) = mpsc::channel(8);
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(observe(uid, session, 600_000, updates, stopped));
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while let Some(value) = received.recv().await {
                if matches!(value, DesktopIdleObservation::Monitoring { .. }) {
                    return value;
                }
            }
            panic!("observer stopped before setup");
        })
        .await
        .expect("observer setup timeout");
        assert!(matches!(result, DesktopIdleObservation::Monitoring { .. }));
        stop.send(true).expect("stop observer");
        task.await.expect("observer task").expect("observer error");
    }
}
