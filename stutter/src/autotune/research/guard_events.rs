//! The raw events behind an attempt's guard facts (frame tail, thermal, power), kept with the second the observer saw each
//! one, retaining observer arrival time for audit, but placing frame/GPU/CPU samples with their elapsed source time and
//! the monitor's measured clock map. Sealing and replay derive the facts through the production objective-signal builder
//! over a window holding only those events; replay refuses a sealed window whose guard values differ from the archive.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::GuardFacts;
use crate::{
    autotune::{
        cpu_throttle::Counter,
        research::{
            action_epochs::{pair_ranges, treated_interval},
            child_verify::AttemptProcess,
        },
        rolling_window::RollingWindow,
    },
    metrics::IntervalRecord,
    recorder::{CpuFreqRecord, FrameEvent, GpuSample},
};

/// The file, beside a study, holding every attempt's raw guard events.
pub const FILE: &str = "resident-guard-events.json";
/// How close to an edge of a stretch an event's arrival second is too close to say which side it belongs to.
pub const UNCERTAINTY_SECONDS: u64 =
    crate::autotune::research::action_epochs::UNCERTAINTY_MS / 1_000;
/// Events kept for one attempt; past it the attempt has no cut guard facts (never a sampled subset).
pub const MAX_EVENTS: usize = 200_000;
/// The origin contract new records are written under (Audit 32 section 5): a Frame or GPU event with no origin is descriptive
/// only, never placed in a phase. A record without the marker was written before it and keeps its legacy placement.
pub const ORIGIN_CONTRACT: u64 = 2;

/// The events the guards may place under the origin contract: an origin-less Frame or GPU event stays in the record as
/// description and is left out of placement, so a phase with none placed has no guard facts (fail closed).
pub(crate) fn placeable(events: &[GuardEvent]) -> Vec<GuardEvent> {
    events
        .iter()
        .filter(|event| {
            !matches!(
                event,
                GuardEvent::Frame { origin: None, .. } | GuardEvent::Gpu { origin: None, .. }
            )
        })
        .cloned()
        .collect()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuardEvent {
    Frame {
        at: u64,
        event: FrameEvent,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<origin::SourceOrigin>,
    },
    Gpu {
        at: u64,
        sample: GpuSample,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<origin::SourceOrigin>,
    },
    CpuFreq {
        at: u64,
        event: CpuFreqRecord,
    },
    /// The CPU's cumulative counters, read at the monitor elapsed time `source_ms`. A missing family was not read.
    CpuThrottle {
        at: u64,
        source_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thermal: Option<Counter>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        power_limit: Option<Counter>,
        /// The owner's proxy election in force when this was recorded, so a replay cannot adopt it later.
        #[serde(default)]
        no_notice_accepted: bool,
    },
    /// A block I/O the monitor attributed to the target, for the I/O case.
    BlockIo {
        at: u64,
        event: crate::recorder::BlockIoRecord,
    },
    /// Frame rows lost with no later valid frame to say so (a source that vanished, a closed epoch): the sequence is incomplete.
    FrameLoss {
        at: u64,
        lost: u64,
    },
    /// One reading of a worker of the campaign's own load, taken by the observer itself.
    Load {
        at: u64,
        pid: u32,
        start_ticks: u64,
        cpu_ticks: u64,
        cpus_allowed: String,
        /// The unified-hierarchy cgroup the observer itself saw the worker in (absent from older records).
        #[serde(default)]
        cgroup: String,
    },
    /// A live diagnosis the controller reported, with the causes it may be said to report.
    Diagnosis {
        at: u64,
        causes: Vec<crate::diagnosis::StutterCause>,
        /// The task the diagnosis was anchored on and the evidence it gave for its hypothesis.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        basis: Vec<String>,
    },
    /// One interval event of the runtime, seen at `at`: the over-5-ms count over all its records, as the production
    /// signal builder sums it, and the events its sources dropped.
    Interval {
        at: u64,
        source_ms: u64,
        records: u64,
        over_5ms: u64,
        lost: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scheduler_timing: Option<crate::metrics::source_clock::SchedulerTiming>,
    },
}

impl GuardEvent {
    /// What one interval event summed over all its records, and what its sources dropped.
    pub(super) fn interval(at: u64, records: &[IntervalRecord], lost: u64) -> Self {
        Self::Interval {
            at,
            source_ms: records
                .iter()
                .map(|record| record.elapsed_ms)
                .max()
                .unwrap_or(0),
            records: records.len() as u64,
            over_5ms: records
                .iter()
                .fold(0u64, |total, record| total.saturating_add(record.over_5ms)),
            lost,
            scheduler_timing: crate::metrics::source_clock::SchedulerTiming::for_records(records),
        }
    }
}

impl super::ResidentObserver {
    /// A live diagnosis while the attempt runs, kept with the raw events for the diagnosis cases.
    pub fn observe_diagnosis(
        &mut self,
        causes: &[crate::diagnosis::StutterCause],
        basis: Vec<String>,
    ) {
        let at = self.now();
        if let Some(running) = self.running.as_mut() {
            running.keep(GuardEvent::Diagnosis {
                at,
                causes: causes.to_vec(),
                basis,
            });
        }
    }
}

/// The guard facts the production builder reads from `window` for the target `pid`, or `None` when any was not observed.
pub(super) fn facts_of(window: &RollingWindow, pid: u32) -> Option<GuardFacts> {
    let members = BTreeSet::from([pid]);
    let signals = window.objective_signals_for_target(pid, &members);
    Some(GuardFacts {
        frame_p99_ms: signals.frame_p99_ms?,
        frame_samples: signals.frame_samples?,
        foreground_over_5ms: signals.foreground_over_5ms?,
        // Guard facts need the CPU's own throttle counters, not a GPU temperature alone.
        thermal_degraded: signals.thermal_degraded.filter(|_| {
            signals.signal_quality.thermal
                == crate::autotune::objective::ObjectiveSignalQuality::Direct
        })?,
        thermal_throttle_count: signals.thermal_throttle_count?,
        cpu_power_limited: signals.cpu_power_limited?,
        gpu_power_limited: signals.gpu_power_limited?,
    })
}

/// The foreground over-5-ms count of the stretch: the interval events lying wholly inside it (the previous one's stamp
/// not before `from`, its own not past `to`, as for the runnable populations). `None` when there is none, when one
/// carried no record, or when one lost events.
fn foreground_over(
    events: &[GuardEvent],
    from: u64,
    to: u64,
    boundaries: &[crate::metrics::source_clock::ClockBracket],
) -> Option<u64> {
    let raw: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Interval {
                source_ms,
                records,
                over_5ms,
                lost,
                scheduler_timing,
                ..
            } => Some((
                *source_ms,
                *records,
                *over_5ms,
                *lost,
                scheduler_timing.clone(),
            )),
            _ => None,
        })
        .collect();
    let intervals: Vec<_> = raw
        .into_iter()
        .map(|(source_ms, records, over_5ms, lost, timing)| {
            Some((source_ms, records, over_5ms, lost, timing?))
        })
        .collect::<Option<_>>()?;
    // The sample times define adjacent histogram intervals. A reordered or duplicated source
    // timestamp makes those boundaries ambiguous, so do not salvage the apparently interior pairs.
    if intervals.windows(2).any(|pair| pair[1].0 <= pair[0].0) {
        return None;
    }
    let mapping = super::super::action_epochs::SourceClockMap::from_timings(
        intervals.iter().map(|interval| &interval.4),
    )?
    .with_gate_boundaries(boundaries)?;
    let mut counted = None::<u64>;
    for pair in intervals.windows(2) {
        let (source_end, records, over_5ms, lost, timing) = &pair[1];
        if !mapping.interval_inside(pair[0].0, *source_end, from, to)
            || !mapping.span_inside(timing.span, from, to)
        {
            continue;
        }
        if *records == 0 || *lost != 0 {
            return None;
        }
        counted = Some(counted.unwrap_or(0u64).saturating_add(*over_5ms));
    }
    counted
}

/// Guard facts over `[from, to)`. Observer arrival seconds are retained as provenance but do not place samples. Source
/// timestamps are mapped through scheduler clock brackets, and the existing whole-second boundary allowance is applied
/// before any guard population is built. Missing timing or a short stretch has no phase-specific guard facts.
pub fn guards_over(events: &[GuardEvent], pid: u32, from: u64, to: u64) -> Option<GuardFacts> {
    guards_over_with_gate_boundaries(events, pid, from, to, &[])
}

/// As `guards_over`, requiring the same measured source clock mapping as the action gate boundaries.
pub(crate) fn guards_over_with_gate_boundaries(
    events: &[GuardEvent],
    pid: u32,
    from: u64,
    to: u64,
    boundaries: &[crate::metrics::source_clock::ClockBracket],
) -> Option<GuardFacts> {
    if !source_sequences_ordered(events) || !origin::origins_sound(events) {
        return None;
    }
    let interval_range = (from, to);
    let (from, to) = (
        from.checked_add(UNCERTAINTY_SECONDS)?,
        to.checked_sub(UNCERTAINTY_SECONDS)?,
    );
    if from >= to {
        return None;
    }
    let timings = events
        .iter()
        .filter_map(|event| match event {
            GuardEvent::Interval {
                scheduler_timing, ..
            } => Some(scheduler_timing.as_ref()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>()?;
    let mapping =
        super::super::action_epochs::SourceClockMap::from_timings(timings.iter().copied())?
            .with_gate_boundaries(boundaries)?;
    // Every stated source origin is bound to this exact anchor, and each placement is widened by its source's stated bound.
    if !origin::origins_bound(events, mapping.anchor()) {
        return None;
    }
    let (frame_bound, gpu_bound) = (
        origin::widest_bound_ns(events, true),
        origin::widest_bound_ns(events, false),
    );
    let mut window = RollingWindow::new(std::time::Duration::from_secs(24 * 3_600));
    // The proxy holds for a window only where every reading in it was made under it.
    let mut every_reading_accepts = true;
    for event in events.iter().filter(|event| match event {
        GuardEvent::Frame { event, .. } => {
            mapping.timestamp_inside_within(event.elapsed_ms, frame_bound, from, to)
        }
        GuardEvent::Gpu { sample, .. } => {
            mapping.timestamp_inside_within(sample.elapsed_ms, gpu_bound, from, to)
        }
        // The kernel stamped this event when it happened: its own source time, on the clock the scheduler spans are on, never
        // the userspace handling time `elapsed_ms`, which a delayed read would move into another phase.
        GuardEvent::CpuFreq { event, .. } => mapping.monotonic_inside(event.timestamp_ns, from, to),
        GuardEvent::CpuThrottle { source_ms, .. } => {
            mapping.timestamp_inside_within(*source_ms, 0, from, to)
        }
        _ => false,
    }) {
        match event {
            GuardEvent::Frame { event, .. } => window.push_frame(event.clone()),
            GuardEvent::Gpu { sample, .. } => window.push_gpu_sample(sample.clone()),
            GuardEvent::CpuFreq { event, .. } => window.push_cpu_freq_event(event.clone()),
            GuardEvent::CpuThrottle {
                source_ms,
                thermal,
                power_limit,
                no_notice_accepted,
                ..
            } => {
                every_reading_accepts &= *no_notice_accepted;
                window.accept_no_power_limit_notice(every_reading_accepts);
                window.push_cpu_throttle(*source_ms, *thermal);
                window.push_cpu_power_limit(*source_ms, *power_limit);
            }
            GuardEvent::Interval { .. }
            | GuardEvent::BlockIo { .. }
            | GuardEvent::Diagnosis { .. }
            | GuardEvent::FrameLoss { .. }
            | GuardEvent::Load { .. } => {}
        }
    }
    Some(GuardFacts {
        foreground_over_5ms: foreground_over(
            events,
            interval_range.0,
            interval_range.1,
            boundaries,
        )?,
        ..facts_of(&window, pid)?
    })
}

/// Each producer's elapsed clock must move forward within this attempt. Mixed producer events may be interleaved, and
/// equal millisecond stamps are valid for sampled sources; a backwards step means the mapped subset is incomplete.
fn source_sequences_ordered(events: &[GuardEvent]) -> bool {
    let (mut frames, mut gpu, mut cpu_freq, mut cpu_stamp) = (None, None, None, None);
    for event in events {
        let (previous, current) = match event {
            GuardEvent::Frame { event, .. } => (&mut frames, event.elapsed_ms),
            GuardEvent::Gpu { sample, .. } => (&mut gpu, sample.elapsed_ms),
            // The kernel stamps of the same events must also move forward: a step back is a different clock generation.
            GuardEvent::CpuFreq { event, .. }
                if cpu_stamp
                    .is_some_and(|prior| event.timestamp_ns != 0 && event.timestamp_ns < prior) =>
            {
                return false;
            }
            GuardEvent::CpuFreq { event, .. } => (&mut cpu_freq, event.elapsed_ms),
            _ => continue,
        };
        if previous.is_some_and(|prior| current < prior) {
            return false;
        }
        *previous = Some(current);
        if let GuardEvent::CpuFreq { event, .. } = event
            && event.timestamp_ns != 0
        {
            cpu_stamp = Some(event.timestamp_ns);
        }
    }
    true
}

/// The authoritative encoding of a run of events (Audit 32 section 5). Each distinct origin becomes one descriptor in the `sources`
/// table under its stable id; an event names it by `src`, its index in the table's ids in sorted order, plus `src_lost` when the
/// source dropped events before it. The id is stable across batches and chunks; the index is the compact reference within one
/// document. Events with no origin are written exactly as before. Every writer of events (sealed chunks, live batches, the study
/// record) uses this.
pub fn encode_events(events: &[GuardEvent]) -> (Value, Value) {
    let ids: Vec<Option<(String, origin::SourceDescriptor, u64)>> = events
        .iter()
        .map(|event| {
            let origin = match event {
                GuardEvent::Frame { origin, .. } | GuardEvent::Gpu { origin, .. } => {
                    origin.as_ref()
                }
                _ => None,
            }?;
            let descriptor = origin::SourceDescriptor::of(origin);
            Some((descriptor.id(), descriptor, origin.lost_before))
        })
        .collect();
    let table: std::collections::BTreeMap<&str, &origin::SourceDescriptor> = ids
        .iter()
        .flatten()
        .map(|(id, descriptor, _)| (id.as_str(), descriptor))
        .collect();
    let index: std::collections::BTreeMap<&str, usize> =
        table.keys().enumerate().map(|(at, id)| (*id, at)).collect();
    let encoded = events
        .iter()
        .zip(&ids)
        .map(|(event, id)| {
            let mut value = serde_json::to_value(event).unwrap_or(Value::Null);
            if let (Some(object), Some((id, _, lost))) = (value.as_object_mut(), id) {
                object.remove("origin");
                object.insert("src".into(), index[id.as_str()].into());
                if *lost != 0 {
                    object.insert("src_lost".into(), (*lost).into());
                }
            }
            value
        })
        .collect();
    let sources = table
        .into_iter()
        .map(|(id, descriptor)| {
            (
                id.to_owned(),
                serde_json::to_value(descriptor).unwrap_or(Value::Null),
            )
        })
        .collect();
    (Value::Array(encoded), Value::Object(sources))
}

/// Decode what `encode_events` wrote, from a document holding `events` and, when any event names a source, `sources`. A reference
/// past the table, a descriptor that does not answer to its id, or a descriptor no event uses is not this encoding: `None`.
/// A document of the earlier format (no table, no references) decodes as before.
pub fn decode_events(doc: &Value) -> Option<Vec<GuardEvent>> {
    let empty = serde_json::Map::new();
    let sources = match doc.get("sources") {
        None => &empty,
        Some(table) => table.as_object()?,
    };
    let mut descriptors = std::collections::BTreeMap::new();
    for (id, raw) in sources {
        let descriptor: origin::SourceDescriptor = serde_json::from_value(raw.clone()).ok()?;
        if descriptor.id() != *id {
            return None;
        }
        descriptors.insert(id.clone(), descriptor);
    }
    let ordered: Vec<&origin::SourceDescriptor> = descriptors.values().collect();
    let mut used = BTreeSet::new();
    let mut out = Vec::new();
    for raw in doc.get("events")?.as_array()? {
        let mut value = raw.clone();
        let object = value.as_object_mut()?;
        let lost = match object.remove("src_lost") {
            None => 0,
            Some(lost) => lost.as_u64().filter(|lost| *lost != 0)?,
        };
        match object.remove("src") {
            Some(reference) => {
                let at = usize::try_from(reference.as_u64()?).ok()?;
                let descriptor = ordered.get(at)?;
                used.insert(at);
                object.insert(
                    "origin".into(),
                    serde_json::to_value(descriptor.origin(lost)).ok()?,
                );
            }
            None if lost != 0 => return None,
            None => {}
        }
        out.push(serde_json::from_value(value).ok()?);
    }
    (used.len() == ordered.len()).then_some(out)
}

/// The events document of finished windows, one entry per attempt, written under the origin contract.
pub fn record(windows: &[super::AttemptResident]) -> Value {
    Value::Array(
        windows
            .iter()
            .map(|window| {
                let (events, sources) = encode_events(&window.guard_events);
                let mut entry = serde_json::json!({
                    "attempt": window.attempt,
                    "pid": window.target.pid, "start_ticks": window.target.start_ticks,
                    "truncated": window.guard_events_truncated,
                    "origin_contract": ORIGIN_CONTRACT,
                    "events": events,
                });
                if sources.as_object().is_some_and(|table| !table.is_empty()) {
                    entry["sources"] = sources;
                }
                entry
            })
            .collect(),
    )
}

/// The attempt's events as the guards may place them: under the origin contract when its entry was written under it.
fn events_of(doc: &[Value], process: &AttemptProcess) -> Option<Vec<GuardEvent>> {
    let entry = doc.iter().find(|w| {
        w["attempt"].as_u64() == Some(u64::from(process.slot))
            && w["pid"].as_u64() == Some(u64::from(process.pid.as_u32()))
            && w["start_ticks"].as_u64() == Some(process.start_ticks)
    })?;
    if entry["truncated"] == true {
        return None;
    }
    let events = decode_events(entry)?;
    match entry.get("origin_contract") {
        None => Some(events),
        Some(contract) if contract.as_u64() == Some(ORIGIN_CONTRACT) => Some(placeable(&events)),
        Some(_) => None,
    }
}

/// Whether every window of the sealed latency `record` carries exactly the guard facts its attempt's archived events give
/// over the window's own stretch.
pub fn record_matches_events(
    record: &Value,
    entry_of: &dyn Fn(&AttemptProcess) -> Option<Value>,
    receipts: &Value,
    processes: &[AttemptProcess],
) -> Result<(), &'static str> {
    const WHY: &str = "ActionGuardsNotFromTheEvents";
    let (pairs, receipts) = (
        record["pairs"].as_array().ok_or(WHY)?,
        receipts.as_array().ok_or(WHY)?,
    );
    let process_of = |slot: &Value| {
        processes
            .iter()
            .find(|p| u64::from(p.slot) == slot.as_u64().unwrap_or(u64::MAX))
    };
    for pair in pairs {
        let (Some(off), Some(on)) = (process_of(&pair["off_slot"]), process_of(&pair["on_slot"]))
        else {
            return Err(WHY);
        };
        let treated = receipts
            .iter()
            .find(|r| {
                r["pid"].as_u64() == Some(u64::from(on.pid.as_u32()))
                    && r["start_ticks"].as_u64() == Some(on.start_ticks)
            })
            .and_then(treated_interval)
            .ok_or(WHY)?;
        let (on_range, off_range) = pair_ranges(treated, on.started_unix, off.started_unix);
        let boundaries = super::super::action_epochs::gate_clock_boundaries(
            receipts
                .iter()
                .find(|r| {
                    r["pid"].as_u64() == Some(u64::from(on.pid.as_u32()))
                        && r["start_ticks"].as_u64() == Some(on.start_ticks)
                })
                .ok_or(WHY)?,
        )
        .ok_or(WHY)?;
        for (process, range, window) in
            [(off, off_range, &pair["off"]), (on, on_range, &pair["on"])]
        {
            // One process's archived entry at a time, so no more than one attempt's events is ever held.
            let entry = entry_of(process).ok_or(WHY)?;
            let raw = events_of(std::slice::from_ref(&entry), process).ok_or(WHY)?;
            let facts = if process.slot == on.slot {
                guards_over_with_gate_boundaries(
                    &raw,
                    process.pid.as_u32(),
                    range.0,
                    range.1,
                    &boundaries,
                )
            } else {
                guards_over(&raw, process.pid.as_u32(), range.0, range.1)
            }
            .ok_or(WHY)?;
            if window["foreground_p99_ms"].as_f64() != Some(facts.frame_p99_ms)
                || window["foreground_samples"].as_u64() != Some(facts.frame_samples)
                || window["foreground_over_5ms"].as_u64() != Some(facts.foreground_over_5ms)
                || window["thermal_degraded"].as_bool() != Some(facts.thermal_degraded)
                || window["thermal_throttle_count"].as_u64() != Some(facts.thermal_throttle_count)
                || window["cpu_power_limited"].as_bool() != Some(facts.cpu_power_limited)
                || window["gpu_power_limited"].as_bool() != Some(facts.gpu_power_limited)
            {
                return Err(WHY);
            }
        }
    }
    Ok(())
}

#[path = "guard_origin.rs"]
pub(crate) mod origin;

#[cfg(test)]
#[path = "guard_events_tests.rs"]
mod tests;
