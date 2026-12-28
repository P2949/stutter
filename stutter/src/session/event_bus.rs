use std::collections::BTreeMap;

use log::warn;
use tokio::sync::mpsc;

use crate::session_events::{MonitorEvent, MonitorEventDeliveryClass};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorEventReliability {
    Reliable,
    Droppable,
    Conflated,
    AuditCritical,
}

#[derive(Debug)]
pub struct MonitorEventSubscriber {
    name: &'static str,
    tx: mpsc::Sender<MonitorEvent>,
}

impl MonitorEventSubscriber {
    pub fn new(name: &'static str, tx: mpsc::Sender<MonitorEvent>) -> Self {
        Self { name, tx }
    }
}

#[derive(Debug)]
pub struct MonitorEventBus {
    subscribers: Vec<MonitorEventSubscriber>,
    dropped: BTreeMap<String, u64>,
    /// The newest conflatable event each full subscriber has not been given, by `(subscriber, kind)`.
    conflated: BTreeMap<(&'static str, &'static str), MonitorEvent>,
    send_bound: std::time::Duration,
}

impl MonitorEventBus {
    pub fn new(tx: Option<mpsc::Sender<MonitorEvent>>) -> Self {
        let subscribers = tx
            .map(|tx| vec![MonitorEventSubscriber::new("remote_stream", tx)])
            .unwrap_or_default();
        Self::with_subscribers(subscribers)
    }

    pub fn with_subscribers(subscribers: Vec<MonitorEventSubscriber>) -> Self {
        Self {
            subscribers,
            dropped: BTreeMap::new(),
            conflated: BTreeMap::new(),
            send_bound: RELIABLE_SEND_BOUND,
        }
    }

    pub async fn emit(&mut self, event: MonitorEvent) {
        match reliability_for_event(&event) {
            MonitorEventReliability::Reliable => self.emit_reliable(event).await,
            MonitorEventReliability::AuditCritical => self.emit_audit_critical(event).await,
            MonitorEventReliability::Conflated => self.emit_conflated(event),
            MonitorEventReliability::Droppable => self.emit_droppable(event),
        }
    }

    pub async fn flush(&mut self) {
        let parked = std::mem::take(&mut self.conflated);
        let subscribers = self.subscriber_handles();
        for ((name, kind), mut event) in parked {
            let Some((_, tx)) = subscribers.iter().find(|(known, _)| *known == name) else {
                continue;
            };
            self.stamp_consumer_loss(name, &mut event);
            if !send_bounded(tx, event, self.send_bound).await {
                self.count_drop(name, kind);
            }
        }
    }

    pub fn dropped_counts(&self) -> &BTreeMap<String, u64> {
        &self.dropped
    }

    pub fn has_drops(&self) -> bool {
        self.dropped.values().any(|count| *count > 0)
    }

    pub fn subscriber_count(&self) -> usize {
        self.subscribers.len()
    }

    async fn emit_reliable(&mut self, event: MonitorEvent) {
        let subscribers = self.subscriber_handles();
        for (name, tx) in subscribers {
            if !send_bounded(&tx, event.clone(), self.send_bound).await {
                self.count_drop(name, event.kind());
                warn!(
                    "monitor_event_channel_closed subscriber={} event={} (closed or stalled past the bound)",
                    name,
                    event.kind(),
                );
            }
        }
    }

    async fn emit_audit_critical(&mut self, event: MonitorEvent) {
        let subscribers = self.subscriber_handles();
        for (name, tx) in subscribers {
            if !send_bounded(&tx, event.clone(), self.send_bound).await {
                self.count_drop(name, event.kind());
                warn!(
                    "audit_critical_monitor_event_undeliverable subscriber={} event={} (closed or stalled past the bound)",
                    name,
                    event.kind(),
                );
            }
        }
    }

    fn emit_conflated(&mut self, event: MonitorEvent) {
        let kind = event.kind();
        let subscribers = self.subscriber_handles();
        for (name, tx) in subscribers {
            // Anything older still parked for this subscriber is superseded: it is lost, and must never arrive after this event.
            if self.conflated.remove(&(name, kind)).is_some() {
                self.count_drop(name, kind);
            }
            let mut delivered = event.clone();
            self.stamp_consumer_loss(name, &mut delivered);
            match tx.try_send(delivered) {
                Ok(()) => {}
                // Parked, not lost: it is delivered at flush unless a newer event supersedes it.
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.conflated.insert((name, kind), event.clone());
                }
                Err(mpsc::error::TrySendError::Closed(_)) => self.count_drop(name, kind),
            }
        }
    }

    /// Tell a subscriber, in the interval it does receive, how many intervals and frames it has lost so far.
    fn stamp_consumer_loss(&self, subscriber: &str, event: &mut MonitorEvent) {
        let lost = |kind: &str| {
            self.dropped
                .get(&format!("{subscriber}:{kind}"))
                .copied()
                .unwrap_or_default()
        };
        if let MonitorEvent::Interval { drop_counters, .. } = event {
            drop_counters.consumer_lost_intervals = lost("interval");
            drop_counters.consumer_lost_frames = lost("frame");
            let own = format!("{subscriber}:");
            drop_counters.consumer_lost_events = self
                .dropped
                .iter()
                .filter_map(|(key, count)| Some((key.strip_prefix(&own)?, count)))
                .filter(|(kind, _)| !matches!(*kind, "interval" | "frame"))
                .map(|(_, count)| *count)
                .sum();
        }
    }

    fn emit_droppable(&mut self, event: MonitorEvent) {
        let kind = event.kind();
        let subscribers = self.subscriber_handles();
        for (name, tx) in subscribers {
            if let Err(err) = tx.try_send(event.clone()) {
                self.count_drop(name, kind);
                warn!(
                    "monitor_event_dropped subscriber={} dropped_event={} err={}",
                    name, kind, err
                );
            }
        }
    }

    fn subscriber_handles(&self) -> Vec<(&'static str, mpsc::Sender<MonitorEvent>)> {
        self.subscribers
            .iter()
            .map(|subscriber| (subscriber.name, subscriber.tx.clone()))
            .collect()
    }

    fn count_drop(&mut self, subscriber: &'static str, kind: &'static str) {
        *self
            .dropped
            .entry(format!("{subscriber}:{kind}"))
            .or_default() += 1;
    }
}

/// Longest a reliable or audit-critical send may wait on a full subscriber before it is counted undelivered.
const RELIABLE_SEND_BOUND: std::time::Duration = std::time::Duration::from_secs(5);

/// Send and report whether the event was delivered; a closed or stalled subscriber cannot hold the bus.
async fn send_bounded(
    tx: &mpsc::Sender<MonitorEvent>,
    event: MonitorEvent,
    bound: std::time::Duration,
) -> bool {
    matches!(
        tokio::time::timeout(bound, tx.send(event)).await,
        Ok(Ok(()))
    )
}

pub fn reliability_for_event(event: &MonitorEvent) -> MonitorEventReliability {
    match event.delivery_class() {
        MonitorEventDeliveryClass::Reliable => MonitorEventReliability::Reliable,
        MonitorEventDeliveryClass::Conflated => MonitorEventReliability::Conflated,
        MonitorEventDeliveryClass::Droppable => MonitorEventReliability::Droppable,
        MonitorEventDeliveryClass::AuditCritical => MonitorEventReliability::AuditCritical,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finished_event(reason: &str) -> MonitorEvent {
        MonitorEvent::Finished {
            reason: reason.to_owned(),
        }
    }

    fn interval_event(elapsed_ms: u64) -> MonitorEvent {
        MonitorEvent::Interval {
            elapsed_ms,
            records: Vec::new(),
            drop_counters: crate::ebpf_loader::DropCountersSnapshot::default(),
        }
    }

    #[tokio::test]
    async fn reliable_events_fan_out_to_all_subscribers() {
        let (a_tx, mut a_rx) = mpsc::channel(4);
        let (b_tx, mut b_rx) = mpsc::channel(4);
        let mut bus = MonitorEventBus::with_subscribers(vec![
            MonitorEventSubscriber::new("recorder", a_tx),
            MonitorEventSubscriber::new("autotune", b_tx),
        ]);

        bus.emit(finished_event("done")).await;

        assert_eq!(a_rx.recv().await.unwrap().kind(), "finished");
        assert_eq!(b_rx.recv().await.unwrap().kind(), "finished");
        assert!(!bus.has_drops());
    }

    #[tokio::test]
    async fn droppable_events_are_dropped_and_counted_under_load() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::with_subscribers(vec![MonitorEventSubscriber::new(
            "remote_stream",
            tx,
        )]);

        bus.emit(MonitorEvent::LiveDiagnosis {
            entry: Box::new(crate::diagnosis::LiveDiagnosisEntry {
                attributed: Default::default(),
                elapsed_ms: 1,
                cause: crate::diagnosis::StutterCause::Unknown,
                confidence: crate::diagnosis::Confidence::Low,
                anchor_class: crate::process_tree::TaskClass::Unknown,
                anchor_comm: "test".to_owned(),
                evidence: Vec::new(),
            }),
        })
        .await;
        bus.emit(MonitorEvent::LiveDiagnosis {
            entry: Box::new(crate::diagnosis::LiveDiagnosisEntry {
                attributed: Default::default(),
                elapsed_ms: 2,
                cause: crate::diagnosis::StutterCause::Unknown,
                confidence: crate::diagnosis::Confidence::Low,
                anchor_class: crate::process_tree::TaskClass::Unknown,
                anchor_comm: "test".to_owned(),
                evidence: Vec::new(),
            }),
        })
        .await;

        assert_eq!(rx.recv().await.unwrap().elapsed_ms(), Some(1));
        assert_eq!(
            bus.dropped_counts().get("remote_stream:live_diagnosis"),
            Some(&1)
        );
        // The next interval this subscriber receives says it lost that event, whatever its kind.
        let mut interval = MonitorEvent::Interval {
            elapsed_ms: 1,
            records: Vec::new(),
            drop_counters: Default::default(),
        };
        bus.stamp_consumer_loss("remote_stream", &mut interval);
        let MonitorEvent::Interval { drop_counters, .. } = interval else {
            unreachable!()
        };
        assert_eq!(drop_counters.consumer_lost_events, 1);
        assert_eq!(drop_counters.total(), 1);
    }

    fn stamped(event: Option<MonitorEvent>) -> (u64, u64, u64) {
        match event {
            Some(MonitorEvent::Interval {
                elapsed_ms,
                drop_counters,
                ..
            }) => (
                elapsed_ms,
                drop_counters.consumer_lost_intervals,
                drop_counters.consumer_lost_frames,
            ),
            other => panic!("expected an interval, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_lost_interval_is_reported_in_the_next_one_and_never_arrives_late() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::new(Some(tx));
        bus.emit(interval_event(1)).await;
        // The queue is full: the second is parked, not yet lost.
        bus.emit(interval_event(2)).await;
        assert_eq!(stamped(rx.recv().await), (1, 0, 0));
        // The third is delivered, says one interval was lost, and supersedes the parked second.
        bus.emit(interval_event(3)).await;
        assert_eq!(stamped(rx.recv().await), (3, 1, 0));
        bus.flush().await;
        assert!(rx.try_recv().is_err(), "a superseded interval arrived late");
    }

    #[tokio::test]
    async fn a_restarted_monitor_starts_its_loss_counts_from_zero() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::new(Some(tx));
        for ms in 1..=3 {
            bus.emit(interval_event(ms)).await;
        }
        assert_eq!(stamped(rx.recv().await), (1, 0, 0));
        bus.flush().await;
        assert!(
            !bus.dropped_counts().is_empty(),
            "the first monitor lost an interval"
        );

        // The monitor restarts: a new bus for the same consumer, with a fresh queue.
        let (tx, mut rx) = mpsc::channel(1);
        let mut restarted = MonitorEventBus::new(Some(tx));
        assert!(restarted.dropped_counts().is_empty());
        restarted.emit(interval_event(10)).await;
        assert_eq!(
            stamped(rx.recv().await),
            (10, 0, 0),
            "nothing carried over from the old bus"
        );
    }

    #[tokio::test]
    async fn one_subscribers_loss_is_not_anothers() {
        let (slow_tx, mut slow_rx) = mpsc::channel(1);
        let (fast_tx, mut fast_rx) = mpsc::channel(8);
        let mut bus = MonitorEventBus::with_subscribers(vec![
            MonitorEventSubscriber::new("slow", slow_tx),
            MonitorEventSubscriber::new("fast", fast_tx),
        ]);
        bus.emit(interval_event(1)).await;
        bus.emit(interval_event(2)).await;
        assert_eq!(stamped(fast_rx.recv().await), (1, 0, 0));
        assert_eq!(stamped(fast_rx.recv().await), (2, 0, 0));
        assert_eq!(stamped(slow_rx.recv().await), (1, 0, 0));
        // Flushing gives only the slow subscriber its parked sample, marked with what it lost.
        bus.flush().await;
        assert_eq!(stamped(slow_rx.recv().await), (2, 0, 0));
        assert!(fast_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn conflated_events_flush_latest_sample() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::with_subscribers(vec![MonitorEventSubscriber::new(
            "status_cache",
            tx,
        )]);

        bus.emit(interval_event(1)).await;
        bus.emit(interval_event(2)).await;
        bus.emit(interval_event(3)).await;
        assert_eq!(rx.recv().await.unwrap().elapsed_ms(), Some(1));

        bus.flush().await;

        assert_eq!(rx.recv().await.unwrap().elapsed_ms(), Some(3));
        assert_eq!(bus.dropped_counts().get("status_cache:interval"), Some(&1));
    }

    #[tokio::test]
    async fn a_parked_interval_that_is_flushed_is_not_counted_lost() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::new(Some(tx));
        bus.emit(interval_event(1)).await;
        bus.emit(interval_event(2)).await;
        assert!(!bus.has_drops());
        assert_eq!(stamped(rx.recv().await), (1, 0, 0));
        bus.flush().await;
        assert_eq!(stamped(rx.recv().await), (2, 0, 0));
        assert!(!bus.has_drops());
    }

    #[tokio::test]
    async fn a_stalled_reliable_subscriber_is_counted_not_awaited_forever() {
        let (tx, _rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::new(Some(tx));
        bus.send_bound = std::time::Duration::from_millis(20);
        bus.emit(finished_event("a")).await;
        bus.emit(finished_event("b")).await;
        assert_eq!(bus.dropped_counts().get("remote_stream:finished"), Some(&1));
    }

    #[tokio::test]
    async fn lost_frames_are_reported_in_an_interval_that_has_no_target_records() {
        let (tx, mut rx) = mpsc::channel(1);
        let mut bus = MonitorEventBus::new(Some(tx));
        let frame = || MonitorEvent::Frame {
            event: Box::default(),
        };
        bus.emit(frame()).await;
        // The queue is saturated: the next two frames are lost.
        bus.emit(frame()).await;
        bus.emit(frame()).await;
        assert_eq!(rx.recv().await.unwrap().kind(), "frame");
        // `interval_event` carries no records.
        bus.emit(interval_event(1)).await;
        assert_eq!(stamped(rx.recv().await), (1, 0, 2));
    }
}
