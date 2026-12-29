use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
};

use super::{
    RollingWindow,
    utils::{is_compile_activity_record, overlap_basis_label},
};
use crate::{
    autotune::objective::{
        ObjectiveSignalQuality, ObjectiveSignalQualitySnapshot, ObjectiveSignals,
    },
    diagnosis::{BLOCK_IO_SIGNIFICANT_NS, IRQ_SIGNIFICANT_NS},
};

const GPU_THERMAL_DEGRADED_MILLIDEGREES: u32 = 85_000;
const GPU_POWER_LIMIT_BUSY_PERCENT: u32 = 95;
const GPU_POWER_LIMIT_LOW_CLOCK_MHZ: u32 = 300;

pub(crate) fn compute_objective_signals(
    window: &RollingWindow,
    runnable_target: Option<(u32, &BTreeMap<u32, u64>)>,
    root_start_ticks: Option<u64>,
) -> ObjectiveSignals {
    // Counted from the same floors the diagnosis uses: a handful of microsecond events is not pressure.
    let block_io_overlap_count = window
        .block_io_events()
        .iter()
        .filter(|event| event.duration_ns >= BLOCK_IO_SIGNIFICANT_NS)
        .count() as u64;
    let block_io_worst_latency_ns = window
        .block_io_events()
        .iter()
        .map(|event| event.duration_ns)
        .max()
        .unwrap_or(0);
    let dirty_writeback_events = window
        .block_io_events()
        .iter()
        .filter(|event| event.rwbs.contains('W') || event.rwbs.contains('F'))
        .count() as u64;
    let block_io_overlap_basis = overlap_basis_label(
        window
            .block_io_events()
            .iter()
            .map(|event| event.correlation_basis.as_ref()),
    );
    let block_io_quality = source_quality_for_block_io_basis(block_io_overlap_basis.as_deref());
    let has_block_io_events = !window.block_io_events().is_empty();

    let irq_worst_event = window
        .irq_events()
        .iter()
        .filter(|event| event.duration_ns > 0)
        .max_by_key(|event| event.duration_ns);
    let irq_overlap_count = window
        .irq_events()
        .iter()
        .filter(|event| event.duration_ns >= IRQ_SIGNIFICANT_NS)
        .count() as u64;
    let irq_worst_overlap_ns = irq_worst_event.map(|event| event.duration_ns).unwrap_or(0);
    let has_irq_events = !window.irq_events().is_empty();

    // The interrupt to move is the one that cost the most over the window, not the one with the
    // single longest handler run.
    let irq_hot = costliest(
        window
            .irq_events()
            .iter()
            .map(|event| (event.irq, event.duration_ns)),
    );
    let irq_hot_total_ns = irq_hot.map(|irq| {
        window
            .irq_events()
            .iter()
            .filter(|event| event.irq == irq)
            .fold(0u64, |total, event| total.saturating_add(event.duration_ns))
    });
    let irq_hot_cpu = irq_hot.and_then(|irq| {
        costliest(
            window
                .irq_events()
                .iter()
                .filter(|event| event.irq == irq)
                .map(|event| (event.cpu, event.duration_ns)),
        )
    });

    let thermal_samples = window
        .gpu_samples()
        .iter()
        .filter_map(|sample| sample.temp_millidegrees)
        .collect::<Vec<_>>();
    let cpu_throttle_events = window.cpu_throttle_events();
    let thermal_throttle_count = (thermal_samples
        .iter()
        .filter(|temp| **temp >= GPU_THERMAL_DEGRADED_MILLIDEGREES)
        .count() as u64)
        .saturating_add(cpu_throttle_events.unwrap_or(0));
    let thermal_degraded = (!thermal_samples.is_empty() || cpu_throttle_events.is_some())
        .then_some(thermal_throttle_count > 0);

    let cpu_power_limited_event = window
        .cpu_freq_events()
        .iter()
        .find(|event| event.freq_khz == 0);
    // A notification or a stopped CPU shows limiting. Their absence proves nothing: an ordinary frequency is compatible
    // with several power states, and a limit already in force raises no further notification (A50-03). Only the owner's
    // named proxy reads an unchanged, completely read counter as "not limited".
    let cpu_power_limited = match window.cpu_power_limit_events() {
        Some(events) if events > 0 => Some(true),
        _ if cpu_power_limited_event.is_some() => Some(true),
        Some(_) if window.no_notice_accepted() => Some(false),
        _ => None,
    };

    let latest_gpu = window.gpu_samples().back();
    let gpu_power_limited_event = window.gpu_samples().iter().find(|sample| {
        sample.gpu_busy_percent.unwrap_or(0) >= GPU_POWER_LIMIT_BUSY_PERCENT
            && sample.gpu_clock_mhz.unwrap_or(u32::MAX) <= GPU_POWER_LIMIT_LOW_CLOCK_MHZ
    });
    // "Not limited" needs both values in every sample: a temperature alone cannot show a busy GPU at a low clock.
    let gpu_power_complete = !window.gpu_samples().is_empty()
        && window
            .gpu_samples()
            .iter()
            .all(|sample| sample.gpu_busy_percent.is_some() && sample.gpu_clock_mhz.is_some());
    let gpu_power_limited = match gpu_power_limited_event {
        Some(_) => Some(true),
        None => gpu_power_complete.then_some(false),
    };
    let gpu_power_limit_reason = gpu_power_limited_event
        .and_then(|sample| sample.power_limit_reason.clone())
        .or_else(|| {
            gpu_power_limited_event
                .is_some()
                .then(|| "busy_high_clock_low".to_owned())
        });
    let gpu_power_quality = if window.gpu_samples().iter().any(|sample| {
        sample.gpu_busy_percent.is_some()
            || sample.gpu_clock_mhz.is_some()
            || sample.temp_millidegrees.is_some()
            || sample.power_microwatts.is_some()
    }) {
        ObjectiveSignalQuality::Direct
    } else {
        ObjectiveSignalQuality::Missing
    };

    // Only intervals whose pressure file was read say anything about memory.
    let pressure_read = || window.intervals().iter().filter(|record| record.psi_read);
    let pressure_intervals = pressure_read().count();
    let memory_pressure_some_avg10_percent = (pressure_intervals > 0).then(|| {
        let total = pressure_read()
            .map(|record| record.mem_psi_some.max(0.0))
            .sum::<f64>();
        (total / pressure_intervals as f64) as f32
    });
    // Swap traffic is system-wide and repeated on each task's record: count it once per interval.
    // Major faults are not used; most of them are ordinary file reads.
    let swapped = window
        .intervals()
        .iter()
        .filter_map(|record| Some((record.elapsed_ms, record.swapped_pages?)))
        .collect::<std::collections::BTreeMap<_, _>>();
    let swap_activity_events =
        (!swapped.is_empty()).then(|| swapped.values().copied().fold(0_u64, u64::saturating_add));
    let mem_stall_spike_count = (pressure_intervals > 0).then(|| {
        pressure_read()
            .map(|record| u64::from(record.mem_psi_spike))
            .fold(0_u64, u64::saturating_add)
    });
    let compile_activity_elapsed = window
        .intervals()
        .iter()
        .filter(|record| is_compile_activity_record(record))
        .map(|record| record.elapsed_ms)
        .collect::<BTreeSet<_>>();
    let compile_activity_intervals = compile_activity_elapsed.len() as u64;
    let compile_activity_samples = window
        .intervals()
        .iter()
        .filter(|record| is_compile_activity_record(record))
        .map(|record| record.samples)
        .fold(0_u64, u64::saturating_add);
    let has_compile_activity = compile_activity_intervals > 0;

    let gpu_active_render_node = latest_gpu.and_then(|sample| sample.render_node.clone());
    let gpu_drm_card = latest_gpu.and_then(|sample| sample.drm_card.clone());

    let signal_quality = ObjectiveSignalQualitySnapshot {
        block_io_overlap: block_io_quality,
        irq_overlap: if has_irq_events {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Missing
        },
        // Direct only with the CPU's own counters: a GPU temperature alone does not observe a CPU action.
        thermal: if cpu_throttle_events.is_some() {
            ObjectiveSignalQuality::Direct
        } else if thermal_degraded.is_some() {
            ObjectiveSignalQuality::Derived
        } else {
            ObjectiveSignalQuality::Missing
        },
        cpu_power: if cpu_power_limited.is_some() {
            ObjectiveSignalQuality::Derived
        } else {
            ObjectiveSignalQuality::Missing
        },
        gpu_power: gpu_power_quality,
        gpu_active_render_node: if gpu_active_render_node.is_some() {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Missing
        },
        memory_pressure: if memory_pressure_some_avg10_percent.is_some() {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Missing
        },
        swap_activity: if swap_activity_events.is_some() {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Missing
        },
        dirty_writeback: if has_block_io_events {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Missing
        },
        // Frames are Direct only when their stream is verified as this workload's application
        // frames with zero unexplained loss; a non-empty window alone proves nothing.
        frame_pacing: if window.frames().is_empty() {
            ObjectiveSignalQuality::Missing
        } else if window
            .frame_stream()
            .is_some_and(|stream| stream.frame_primary_eligible().is_ok())
        {
            ObjectiveSignalQuality::Direct
        } else {
            ObjectiveSignalQuality::Approximate
        },
        foreground_latency: if window.intervals().is_empty() {
            ObjectiveSignalQuality::Missing
        } else {
            ObjectiveSignalQuality::Derived
        },
        compile_throughput: ObjectiveSignalQuality::Missing,
        runnable_latency: ObjectiveSignalQuality::Missing,
    };

    let irq_quality = if has_irq_events {
        ObjectiveSignalQuality::Direct
    } else {
        ObjectiveSignalQuality::Missing
    };
    let block_io_overlap_trust = has_block_io_events.then(|| block_io_quality.as_str().to_owned());
    let irq_overlap_trust = has_irq_events.then(|| irq_quality.as_str().to_owned());
    let irq_overlap_basis = has_irq_events.then(|| "irq-duration".to_owned());

    let mut signals = ObjectiveSignals {
        block_io_overlap_count: has_block_io_events.then_some(block_io_overlap_count),
        block_io_worst_latency_ns: has_block_io_events.then_some(block_io_worst_latency_ns),
        block_io_overlap_basis,
        block_io_overlap_trust,
        irq_overlap_count: has_irq_events.then_some(irq_overlap_count),
        irq_worst_overlap_ns: has_irq_events.then_some(irq_worst_overlap_ns),
        irq_hot_irq: irq_hot,
        irq_hot_cpu,
        irq_hot_total_ns,
        irq_overlap_basis,
        irq_overlap_trust,
        thermal_degraded,
        thermal_throttle_count: thermal_degraded.map(|_| thermal_throttle_count),
        cpu_power_limited,
        cpu_power_limited_cpu: cpu_power_limited_event.map(|event| event.cpu),
        cpu_power_limit_source: cpu_power_limited_event.map(|_| "cpu_freq_zero_khz".to_owned()),
        cpu_power_limited_policy: cpu_power_limited_event.map(|event| format!("cpu{}", event.cpu)),
        gpu_power_limited,
        gpu_power_limit_reason,
        gpu_busy_percent: latest_gpu.and_then(|sample| sample.gpu_busy_percent),
        gpu_clock_mhz: latest_gpu.and_then(|sample| sample.gpu_clock_mhz),
        gpu_temp_millidegrees: latest_gpu.and_then(|sample| sample.temp_millidegrees),
        gpu_drm_card,
        gpu_active_render_node,
        gpu_focus_confidence: latest_gpu
            .and_then(|sample| sample.render_node.as_ref())
            .map(|_| 0.85),
        gpu_focus_source: latest_gpu
            .and_then(|sample| sample.render_node.as_ref())
            .map(|_| "gpu_sample".to_owned()),
        memory_pressure_some_avg10_percent,
        swap_activity_events,
        mem_stall_spike_count,
        dirty_writeback_events: has_block_io_events.then_some(dirty_writeback_events),
        frame_p99_ms: (!window.frames().is_empty()).then(|| window.frame_p99_ms()),
        frame_samples: Some(window.frames().len() as u64),
        foreground_over_5ms: Some(
            window
                .intervals()
                .iter()
                .map(|record| record.over_5ms)
                .fold(0_u64, u64::saturating_add),
        ),
        compile_activity_intervals: has_compile_activity.then_some(compile_activity_intervals),
        compile_activity_samples: has_compile_activity.then_some(compile_activity_samples),
        compile_activity_source: has_compile_activity
            .then(|| "build-compiler-linker-intervals".to_owned()),
        signal_quality,
        ..ObjectiveSignals::default()
    };
    signals.set_runnable_latency_from_records(window.intervals().iter().filter(|record| {
        runnable_target.is_some_and(|(root, members)| {
            // Only a record of the very process counts: every member is an exact (pid, start) identity, so an earlier
            // holder of a reused pid, root or descendant, is not mixed in. A record that states no start, a member whose
            // start is unknown and a root whose start is unknown qualify nothing.
            root > 0
                && root_start_ticks
                    .is_some_and(|root_start| members.get(&root) == Some(&root_start))
                && record
                    .process_pid
                    .zip(record.process_start_ticks)
                    .is_some_and(|(pid, start)| members.get(&pid) == Some(&start))
        })
    }));
    signals.runnable_target_root_pid = runnable_target.map(|(root, _)| root);
    let work = crate::workload_progress::completed_fixed_work(
        window
            .workload_progress()
            .iter()
            .filter(|record| {
                runnable_target.is_some_and(|(root, _)| record.progress.target_root_pid == root)
            })
            .map(|record| &record.progress),
    )
    .and_then(|work| {
        if work.start.identity.kind == crate::workload_progress::WorkloadKind::Compile {
            Ok(work)
        } else {
            Err("completed work is not a compile workload".to_owned())
        }
    });
    signals.signal_quality.compile_throughput = if work.is_ok() {
        ObjectiveSignalQuality::Direct
    } else {
        ObjectiveSignalQuality::Missing
    };
    signals.compile_fixed_work_unavailable_reason = work.as_ref().err().cloned();
    signals.compile_fixed_work = work.ok();
    signals
}

fn source_quality_for_block_io_basis(basis: Option<&str>) -> ObjectiveSignalQuality {
    match basis {
        Some("request-pointer") => ObjectiveSignalQuality::Direct,
        Some(_) => ObjectiveSignalQuality::Approximate,
        None => ObjectiveSignalQuality::Missing,
    }
}

/// The key whose durations add up to the most, the lowest one on a tie; none without any time.
fn costliest(events: impl Iterator<Item = (u32, u64)>) -> Option<u32> {
    let mut totals = BTreeMap::<u32, u64>::new();
    for (key, duration_ns) in events {
        let total = totals.entry(key).or_default();
        *total = total.saturating_add(duration_ns);
    }
    totals
        .into_iter()
        .filter(|(_, total)| *total > 0)
        .max_by_key(|(key, total)| (*total, Reverse(*key)))
        .map(|(key, _)| key)
}
