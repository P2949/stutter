//! The pausable monitor task, with stand-in monitors.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use super::*;

fn event() -> MonitorEvent {
    MonitorEvent::Finished {
        reason: "stand-in".to_owned(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Behaviour {
    /// Sends an event, ends when stopped.
    Sound,
    /// Never ends when asked to.
    Deaf,
    /// Started again, it ends at once without a word.
    RestartDies,
    /// Started again, it stays silent.
    RestartSilent,
}

#[derive(Clone, Default)]
struct Seen {
    started: Arc<AtomicUsize>,
    ended: Arc<AtomicUsize>,
}

fn stand_in(
    behaviour: Behaviour,
    seen: Seen,
) -> impl FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task {
    move |events, stop| {
        let first = seen.started.fetch_add(1, Ordering::SeqCst) == 0;
        let ended = seen.ended.clone();
        tokio::spawn(async move {
            match behaviour {
                Behaviour::RestartDies if !first => return Ok("died".to_owned()),
                Behaviour::RestartSilent if !first => {}
                _ => {
                    events.send(event()).await.ok();
                }
            }
            let _ = stop.await;
            if behaviour == Behaviour::Deaf {
                std::future::pending::<()>().await;
            }
            events.send(event()).await.ok();
            ended.fetch_add(1, Ordering::SeqCst);
            Ok("stopped".to_owned())
        })
    }
}

const SHORT: Duration = Duration::from_millis(100);

type StandIn = Box<dyn FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task>;

fn monitor(behaviour: Behaviour) -> (PausableMonitor<StandIn>, Seen, oneshot::Sender<()>) {
    let seen = Seen::default();
    let (external, external_rx) = oneshot::channel();
    let monitor = PausableMonitor::start(
        Box::new(stand_in(behaviour, seen.clone())) as StandIn,
        external_rx,
    )
    .with_deadlines(SHORT, SHORT);
    (monitor, seen, external)
}

/// Poll the way the session does: other work runs beside the monitor and the loop looks again after each turn.
async fn turn<S>(monitor: &mut PausableMonitor<S>) -> Option<Option<MonitorEvent>>
where
    S: FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task,
{
    tokio::time::timeout(Duration::from_millis(10), monitor.next())
        .await
        .ok()
}

#[tokio::test]
async fn a_stop_and_a_restart_complete_while_the_loop_keeps_running() {
    let (mut monitor, seen, _external) = monitor(Behaviour::Sound);
    assert!(monitor.next().await.is_some());
    assert!(!monitor.begin_resume(), "one already runs");
    monitor.begin_pause();
    assert!(!monitor.stopped(), "asked, not yet ended");
    for _ in 0..50 {
        if monitor.stopped() {
            break;
        }
        assert!(
            !matches!(turn(&mut monitor).await, Some(Some(_))),
            "a stopping monitor delivers nothing"
        );
    }
    assert!(monitor.stopped());
    assert_eq!(seen.ended.load(Ordering::SeqCst), 1);
    assert!(
        turn(&mut monitor).await.is_none(),
        "paused, the loop is not ended"
    );
    assert!(monitor.begin_resume());
    assert!(!monitor.ready(), "started is not ready");
    assert!(monitor.next().await.is_some());
    assert!(monitor.ready());
    assert_eq!(seen.started.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_monitor_that_will_not_stop_or_come_back_ends_the_session_in_bounded_time() {
    for (behaviour, reason) in [
        (Behaviour::Deaf, "MonitorStopTimedOut"),
        (Behaviour::RestartDies, "MonitorRestartFailed"),
        (Behaviour::RestartSilent, "MonitorRestartNotReady"),
    ] {
        let (mut monitor, _seen, _external) = monitor(behaviour);
        assert!(monitor.next().await.is_some());
        monitor.begin_pause();
        if behaviour != Behaviour::Deaf {
            while !monitor.stopped() {
                turn(&mut monitor).await;
            }
            assert!(monitor.begin_resume());
        }
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while monitor.failed().is_none() {
                monitor.next().await;
            }
        })
        .await;
        assert!(ended.is_ok(), "{reason}");
        assert_eq!(monitor.failed(), Some(reason));
        assert!(monitor.next().await.is_none());
        assert!(!monitor.begin_resume());
        assert_eq!(monitor.finish(false).await.unwrap_err().to_string(), reason);
    }
}

#[tokio::test]
async fn the_external_stop_ends_the_session_running_stopping_or_paused() {
    for turns in [None, Some(0), Some(50)] {
        let (mut monitor, seen, external) = monitor(Behaviour::Sound);
        assert!(monitor.next().await.is_some());
        if let Some(turns) = turns {
            monitor.begin_pause();
            for _ in 0..turns {
                if monitor.stopped() {
                    break;
                }
                turn(&mut monitor).await;
            }
        }
        external.send(()).unwrap();
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            while monitor.next().await.is_some() {}
        })
        .await;
        assert!(ended.is_ok(), "{turns:?}");
        assert!(!monitor.begin_resume(), "a stopping session starts nothing");
        assert!(monitor.finish(false).await.is_ok());
        assert_eq!(seen.ended.load(Ordering::SeqCst), 1, "{turns:?}");
    }
}
