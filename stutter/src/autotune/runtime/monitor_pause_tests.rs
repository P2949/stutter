//! The pausable monitor task, with a stand-in monitor.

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

/// A monitor that sends one event, waits to be stopped, and sends a last one.
fn stand_in(
    started: Arc<AtomicUsize>,
    ended: Arc<AtomicUsize>,
) -> impl FnMut(mpsc::Sender<MonitorEvent>, oneshot::Receiver<()>) -> Task {
    move |events, stop| {
        started.fetch_add(1, Ordering::SeqCst);
        let ended = ended.clone();
        tokio::spawn(async move {
            events.send(event()).await.ok();
            let _ = stop.await;
            events.send(event()).await.ok();
            ended.fetch_add(1, Ordering::SeqCst);
            Ok("stopped".to_owned())
        })
    }
}

#[tokio::test]
async fn a_pause_ends_the_monitor_before_returning_and_a_resume_starts_another() {
    let (started, ended) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (_external, external_rx) = oneshot::channel();
    let mut monitor = PausableMonitor::start(stand_in(started.clone(), ended.clone()), external_rx);
    assert!(monitor.next().await.is_some());
    assert!(!monitor.resume(), "one already runs");
    monitor.pause().await.unwrap();
    assert!(monitor.paused());
    assert_eq!(ended.load(Ordering::SeqCst), 1);
    // Paused, the stream waits; it does not end the session.
    let waited = tokio::time::timeout(std::time::Duration::from_millis(50), monitor.next()).await;
    assert!(waited.is_err());
    assert!(monitor.resume());
    assert!(monitor.next().await.is_some());
    assert_eq!(started.load(Ordering::SeqCst), 2);
    assert!(monitor.finish(true).await.is_err());
}

#[tokio::test]
async fn the_external_stop_ends_the_stream_running_or_paused() {
    for pause in [false, true] {
        let (started, ended) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (external, external_rx) = oneshot::channel();
        let mut monitor =
            PausableMonitor::start(stand_in(started.clone(), ended.clone()), external_rx);
        assert!(monitor.next().await.is_some());
        if pause {
            monitor.pause().await.unwrap();
        }
        external.send(()).unwrap();
        while monitor.next().await.is_some() {}
        assert!(!monitor.resume(), "a stopping session starts nothing");
        let result = monitor.finish(false).await.unwrap();
        assert_eq!(result == "stopped", !pause, "{result}");
        assert_eq!(ended.load(Ordering::SeqCst), 1);
    }
}
