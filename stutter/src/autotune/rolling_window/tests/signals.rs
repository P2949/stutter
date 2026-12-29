use super::*;

#[test]
fn objective_signals_mark_missing_io_and_irq_evidence_as_none() {
    let window = RollingWindow::new(Duration::from_secs(30));

    let signals = window.objective_signals();

    assert_eq!(signals.block_io_overlap_count, None);
    assert_eq!(signals.block_io_worst_latency_ns, None);
    assert_eq!(signals.irq_overlap_count, None);
    assert_eq!(signals.irq_worst_overlap_ns, None);
    assert_eq!(signals.irq_hot_irq, None);
    assert_eq!(signals.irq_hot_cpu, None);
    assert_eq!(signals.cpu_power_limited_cpu, None);
    assert_eq!(signals.gpu_busy_percent, None);
    assert_eq!(signals.gpu_clock_mhz, None);
    assert_eq!(signals.gpu_temp_millidegrees, None);
    assert_eq!(signals.dirty_writeback_events, None);
    assert_eq!(
        signals.signal_quality.memory_pressure,
        ObjectiveSignalQuality::Missing
    );
    assert_eq!(
        signals.signal_quality.block_io_overlap,
        ObjectiveSignalQuality::Missing
    );
}

#[test]
fn objective_signals_collect_io_irq_thermal_and_power_indicators() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_interval(interval(1_000, 10));
    window.push_irq_event(irq_event(1_100, 3_000_000));
    window.push_block_io_event(block_io_event(1_200, 8_000_000));
    window.push_gpu_sample(gpu_sample(1_300, 90_000));
    window.push_cpu_freq_event(CpuFreqRecord {
        elapsed_ms: 1_400,
        cpu: 0,
        freq_khz: 0,
        timestamp_ns: 123,
    });

    let signals = window.objective_signals();

    assert_eq!(signals.block_io_overlap_count, Some(1));
    assert_eq!(signals.block_io_worst_latency_ns, Some(8_000_000));
    assert_eq!(
        signals.block_io_overlap_basis.as_deref(),
        Some("dev-sector")
    );
    assert_eq!(
        signals.block_io_overlap_trust.as_deref(),
        Some("approximate")
    );
    assert_eq!(signals.irq_overlap_count, Some(1));
    assert_eq!(signals.irq_worst_overlap_ns, Some(3_000_000));
    assert_eq!(signals.irq_hot_irq, Some(44));
    assert_eq!(signals.irq_hot_cpu, Some(2));
    assert_eq!(signals.irq_overlap_basis.as_deref(), Some("irq-duration"));
    assert_eq!(signals.irq_overlap_trust.as_deref(), Some("direct"));
    assert_eq!(signals.thermal_degraded, Some(true));
    assert_eq!(signals.thermal_throttle_count, Some(1));
    assert_eq!(signals.cpu_power_limited, Some(true));
    assert_eq!(signals.cpu_power_limited_cpu, Some(0));
    assert_eq!(
        signals.cpu_power_limit_source.as_deref(),
        Some("cpu_freq_zero_khz")
    );
    assert_eq!(signals.cpu_power_limited_policy.as_deref(), Some("cpu0"));
    assert_eq!(signals.gpu_power_limited, Some(true));
    assert_eq!(
        signals.gpu_power_limit_reason.as_deref(),
        Some("busy_high_clock_low")
    );
    assert_eq!(signals.gpu_busy_percent, Some(96));
    assert_eq!(signals.gpu_clock_mhz, Some(250));
    assert_eq!(signals.gpu_temp_millidegrees, Some(90_000));
    assert_eq!(signals.memory_pressure_some_avg10_percent, Some(0.0));
    assert_eq!(signals.swap_activity_events, Some(0));
    assert_eq!(signals.dirty_writeback_events, Some(0));
    assert_eq!(
        signals.signal_quality.block_io_overlap,
        ObjectiveSignalQuality::Approximate
    );
    assert_eq!(
        signals.signal_quality.irq_overlap,
        ObjectiveSignalQuality::Direct
    );
    assert_eq!(
        signals.signal_quality.memory_pressure,
        ObjectiveSignalQuality::Direct
    );
}

#[test]
fn objective_signals_detect_compile_activity_without_throughput() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_interval(IntervalRecord {
        elapsed_ms: 1_000,
        samples: 10,
        class: TaskClass::BuildJob,
        ..IntervalRecord::default()
    });
    window.push_interval(IntervalRecord {
        elapsed_ms: 1_000,
        samples: 25,
        class: TaskClass::Compiler,
        ..IntervalRecord::default()
    });
    window.push_interval(IntervalRecord {
        elapsed_ms: 2_000,
        samples: 5,
        class: TaskClass::Linker,
        ..IntervalRecord::default()
    });
    window.push_interval(IntervalRecord {
        elapsed_ms: 3_000,
        samples: 50,
        class: TaskClass::Indexer,
        ..IntervalRecord::default()
    });

    let signals = window.objective_signals();

    assert_eq!(signals.compile_activity_intervals, Some(2));
    assert_eq!(signals.compile_activity_samples, Some(40));
    assert_eq!(
        signals.compile_activity_source.as_deref(),
        Some("build-compiler-linker-intervals")
    );
    assert_eq!(
        signals.signal_quality.compile_throughput,
        ObjectiveSignalQuality::Missing
    );
}

#[test]
fn objective_signals_preserve_gpu_identity_when_sample_has_it() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_gpu_sample(GpuSample {
        elapsed_ms: 1_000,
        drm_card: Some("card1".to_owned()),
        render_node: Some("renderD129".to_owned()),
        gpu_busy_percent: Some(55),
        ..GpuSample::default()
    });

    let signals = window.objective_signals();

    assert_eq!(signals.gpu_drm_card.as_deref(), Some("card1"));
    assert_eq!(
        signals.gpu_active_render_node.as_deref(),
        Some("renderD129")
    );
    assert_eq!(
        signals.signal_quality.gpu_active_render_node,
        ObjectiveSignalQuality::Direct
    );
}

#[test]
fn frames_are_direct_only_when_their_stream_is_verified_and_lossless() {
    use crate::telemetry::{
        frame_source::{Attribution, MeasurementStage},
        quality::StreamQuality,
    };
    let mut window = RollingWindow::new(Duration::from_secs(30));
    assert_eq!(
        window.objective_signals().signal_quality.frame_pacing,
        ObjectiveSignalQuality::Missing
    );
    window.push_frame(FrameEvent {
        elapsed_ms: 100,
        frametime_ms: 16.6,
    });
    // Non-empty but unattributed frames are not a direct frame-primary signal.
    assert_eq!(
        window.objective_signals().signal_quality.frame_pacing,
        ObjectiveSignalQuality::Approximate
    );
    let verified = StreamQuality {
        attribution: Attribution::ValidatedDirect,
        stage: MeasurementStage::ApplicationFrame,
        unexplained_sequence_gaps: 0,
        dropped_frames: 0,
        alignment_uncertainty_ms: 0.5,
        source_healthy: true,
    };
    window.attest_frame_stream(StreamQuality {
        dropped_frames: 1,
        ..verified.clone()
    });
    assert_eq!(
        window.objective_signals().signal_quality.frame_pacing,
        ObjectiveSignalQuality::Approximate
    );
    window.attest_frame_stream(verified);
    assert_eq!(
        window.objective_signals().signal_quality.frame_pacing,
        ObjectiveSignalQuality::Direct
    );
}

#[test]
fn unread_pressure_is_unknown_and_major_faults_are_not_swap() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    let mut record = interval(1_000, 10);
    record.psi_read = false;
    record.swapped_pages = None;
    record.major_faults = 500;
    window.push_interval(record);

    let signals = window.objective_signals();

    assert_eq!(signals.memory_pressure_some_avg10_percent, None);
    assert_eq!(signals.swap_activity_events, None);
}

#[test]
fn swap_traffic_repeated_on_each_task_record_is_counted_once() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    for task in [1, 2] {
        let mut record = interval(1_000, 10);
        record.task = task;
        record.swapped_pages = Some(7);
        window.push_interval(record);
    }

    assert_eq!(window.objective_signals().swap_activity_events, Some(7));
}

#[test]
fn the_hot_interrupt_is_the_costliest_over_the_window() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_interval(interval(1_000, 10));
    // One long run of interrupt 44, against many shorter runs of interrupt 45.
    window.push_irq_event(irq_event(1_100, 3_000_000));
    for at in 0..4 {
        let mut event = irq_event(1_200 + at, 1_000_000);
        event.irq = 45;
        event.cpu = 5;
        window.push_irq_event(event);
    }

    let signals = window.objective_signals();

    assert_eq!(signals.irq_hot_irq, Some(45));
    assert_eq!(signals.irq_hot_cpu, Some(5));
    assert_eq!(signals.irq_worst_overlap_ns, Some(3_000_000));
    // And it is scored by all its runs together, not by the other interrupt's longer one.
    assert_eq!(signals.irq_hot_total_ns, Some(4_000_000));
}

#[test]
fn a_gpu_is_power_limited_only_when_busy_and_at_a_low_clock_in_megahertz() {
    let limited = |busy: Option<u32>, clock: Option<u32>| {
        let mut window = RollingWindow::new(Duration::from_secs(30));
        window.push_gpu_sample(GpuSample {
            elapsed_ms: 1,
            gpu_busy_percent: busy,
            gpu_clock_mhz: clock,
            ..GpuSample::default()
        });
        window.objective_signals().gpu_power_limited
    };
    // 1,478,000,000 Hz is 1478 MHz: a busy GPU at a normal clock is not power limited.
    assert_eq!(limited(Some(100), Some(1478)), Some(false));
    // Busy and starved of clock is.
    assert_eq!(limited(Some(95), Some(300)), Some(true));
    assert_eq!(limited(Some(100), Some(250)), Some(true));
    // Either edge missed: a low clock while idle, or just past the clock bound.
    assert_eq!(limited(Some(94), Some(250)), Some(false));
    assert_eq!(limited(Some(100), Some(301)), Some(false));
    // An unread value proves nothing either way (A50-03).
    assert_eq!(limited(Some(100), None), None);
    assert_eq!(limited(None, Some(250)), None);
}

#[test]
fn a_gpu_temperature_alone_is_not_the_cpus_thermal_evidence() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_interval(interval(1_000, 10));
    window.push_gpu_sample(gpu_sample(1_100, 40_000));
    let gpu_only = window.objective_signals();
    assert_eq!(gpu_only.thermal_degraded, Some(false));
    assert_eq!(
        gpu_only.signal_quality.thermal,
        ObjectiveSignalQuality::Derived
    );
    // One reading of the throttle counter measures nothing; two are the CPU's own evidence.
    window.push_cpu_throttle(1_200, crate::autotune::cpu_throttle::Counter::of(7));
    assert_eq!(
        window.objective_signals().signal_quality.thermal,
        ObjectiveSignalQuality::Derived
    );
    window.push_cpu_throttle(1_300, crate::autotune::cpu_throttle::Counter::of(9));
    let with_cpu = window.objective_signals();
    assert_eq!(with_cpu.thermal_degraded, Some(true));
    assert_eq!(with_cpu.thermal_throttle_count, Some(2));
    assert_eq!(
        with_cpu.signal_quality.thermal,
        ObjectiveSignalQuality::Direct
    );
}

#[test]
fn brief_interrupts_and_block_io_are_not_counted_as_overlap() {
    let mut window = RollingWindow::new(Duration::from_secs(30));
    window.push_interval(interval(1_000, 10));
    for at in [1_100, 1_101, 1_102] {
        window.push_irq_event(irq_event(at, 5_000));
    }
    window.push_block_io_event(block_io_event(1_200, 5_000));

    let signals = window.objective_signals();

    assert_eq!(signals.irq_overlap_count, Some(0));
    assert_eq!(signals.block_io_overlap_count, Some(0));
}
