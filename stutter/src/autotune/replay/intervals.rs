//! The interval events a recording is replayed as.

use std::collections::BTreeMap;

use crate::{metrics::IntervalRecord, session_events::MonitorEvent, session_io};

/// One event for each interval the loss series names, holding that interval's records (none, if it had none) and the
/// loss as it then stood (PLAN T-03). A recording without the series replays one event per record under the session's
/// total.
pub(super) fn interval_events(artifacts: &session_io::RunArtifacts) -> Vec<MonitorEvent> {
    let session_total = |record: &IntervalRecord| MonitorEvent::Interval {
        elapsed_ms: record.elapsed_ms,
        records: vec![record.clone()],
        drop_counters: artifacts.session.core.drop_counters.clone(),
    };
    if artifacts.loss_series.is_empty() {
        return artifacts.intervals.iter().map(session_total).collect();
    }
    let mut records = BTreeMap::<u64, Vec<IntervalRecord>>::new();
    for record in &artifacts.intervals {
        records
            .entry(record.elapsed_ms)
            .or_default()
            .push(record.clone());
    }
    let mut events = artifacts
        .loss_series
        .iter()
        .map(|sample| MonitorEvent::Interval {
            elapsed_ms: sample.elapsed_ms,
            records: records.remove(&sample.elapsed_ms).unwrap_or_default(),
            drop_counters: sample.drop_counters.clone(),
        })
        .collect::<Vec<_>>();
    // Records the series does not name keep the session's total rather than being left out.
    events.extend(records.values().flatten().map(session_total));
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{artifacts::ArtifactSelection, recorder::LossSample};

    fn record(elapsed_ms: u64, task: u32) -> IntervalRecord {
        IntervalRecord {
            elapsed_ms,
            task,
            ..Default::default()
        }
    }

    fn lost(event: &MonitorEvent) -> (u64, usize, u64) {
        let MonitorEvent::Interval {
            elapsed_ms,
            records,
            drop_counters,
        } = event
        else {
            panic!("not an interval");
        };
        (
            *elapsed_ms,
            records.len(),
            drop_counters.ringbuf_reserve_failed,
        )
    }

    #[test]
    fn replay_shows_when_loss_happened_including_an_interval_with_no_records() {
        let root = tempfile::tempdir().unwrap();
        crate::recording_fixture_tests::write_minimal_recording_fixture(root.path());
        let lines = |values: Vec<serde_json::Value>| {
            values
                .iter()
                .map(|value| format!("{value}\n"))
                .collect::<String>()
        };
        let series = [(1000, 0), (2000, 3), (3000, 3)].map(|(elapsed_ms, lost)| {
            let drop_counters = crate::ebpf_loader::DropCountersSnapshot {
                ringbuf_reserve_failed: lost,
                ..Default::default()
            };
            serde_json::to_value(LossSample {
                elapsed_ms,
                drop_counters,
            })
            .unwrap()
        });
        std::fs::write(root.path().join("loss_series.json"), lines(series.to_vec())).unwrap();
        let records = [
            record(1000, 1),
            record(1000, 2),
            record(3000, 1),
            record(4000, 1),
        ];
        std::fs::write(
            root.path().join("interval.json"),
            lines(
                records
                    .iter()
                    .map(|r| serde_json::to_value(r).unwrap())
                    .collect(),
            ),
        )
        .unwrap();

        let mut artifacts =
            session_io::load_run_artifacts(root.path(), ArtifactSelection::autotune_replay())
                .unwrap();
        artifacts.session.core.drop_counters.ringbuf_reserve_failed = 3;
        let events = interval_events(&artifacts);
        assert_eq!(
            events.iter().map(lost).collect::<Vec<_>>(),
            [(1000, 2, 0), (2000, 0, 3), (3000, 1, 3), (4000, 1, 3)]
        );

        artifacts.loss_series.clear();
        let without = interval_events(&artifacts);
        assert_eq!(
            without.iter().map(lost).collect::<Vec<_>>()[0],
            (1000, 1, 3)
        );
        assert_eq!(without.len(), 4);
    }
}
