//! Supporting evidence counts only when it concerns the delayed task, on its CPU, near its delay (PLAN R2-06).

use super::*;
use crate::recorder::{CpuFreqRecord, MigrationEventRecord};

const TASK: u32 = 456;
const WINDOW_NS: u64 = 10_000_000;

fn cluster() -> SpikeCluster {
    spike_cluster(vec![spike_point(
        TASK,
        TaskClass::Game,
        "RenderThread",
        8_000_000,
    )])
}

fn mentions(artifacts: &RunArtifacts, needle: &str) -> bool {
    let diagnosis = diagnose_cluster(&cluster(), artifacts, WINDOW_NS);
    candidate(&diagnosis, StutterCause::GameThreadSchedulerDelay)
        .evidence
        .iter()
        .any(|evidence| evidence.message.contains(needle))
}

#[test]
fn a_frequency_drop_is_a_later_lower_reading_on_the_delayed_tasks_cpu() {
    let cpu = cluster().points[0].cpu;
    let drops = |on: u32, readings: [(u64, u32); 2]| {
        let artifacts = RunArtifacts {
            cpu_freq_events: readings
                .iter()
                .map(|(timestamp_ns, freq_khz)| CpuFreqRecord {
                    elapsed_ms: 100,
                    cpu: on,
                    freq_khz: *freq_khz,
                    timestamp_ns: *timestamp_ns,
                })
                .collect(),
            ..Default::default()
        };
        mentions(&artifacts, "CPU frequency drop")
    };
    let (early, late) = (99_000_000, 100_000_000);
    assert!(drops(cpu, [(early, 4_000_000), (late, 2_000_000)]));
    assert!(
        !drops(cpu, [(early, 2_000_000), (late, 4_000_000)]),
        "a rise is not a drop"
    );
    assert!(
        !drops(cpu + 7, [(early, 4_000_000), (late, 2_000_000)]),
        "another CPU"
    );
}

#[test]
fn a_migration_and_page_faults_count_only_for_the_delayed_task() {
    let migrated = |tid: u32, elapsed_ms: u64| {
        let artifacts = RunArtifacts {
            migration_events: vec![MigrationEventRecord {
                elapsed_ms,
                tid: tid.into(),
                from_cpu: 0,
                to_cpu: 1,
                timestamp_ns: 100_000_000,
            }],
            ..Default::default()
        };
        mentions(&artifacts, "task migration")
    };
    assert!(migrated(TASK, 100));
    assert!(!migrated(TASK + 1, 100), "another task");
    assert!(!migrated(TASK, 300), "another time");

    let faulted = |task: u32| {
        let artifacts = RunArtifacts {
            intervals: vec![IntervalRecord {
                elapsed_ms: 100,
                task,
                major_faults: 3,
                ..Default::default()
            }],
            ..Default::default()
        };
        mentions(&artifacts, "page fault")
    };
    assert!(faulted(TASK));
    assert!(!faulted(TASK + 1), "another task");
}

#[test]
fn gpu_samples_count_only_inside_the_configured_window() {
    let sample = |window_ms: u64| {
        let config = DiagnosisConfig {
            gpu_sample_window_ms: window_ms,
            ..Default::default()
        };
        let artifacts = RunArtifacts {
            gpu_samples: vec![GpuSample {
                elapsed_ms: 140,
                gpu_busy_percent: Some(99),
                ..Default::default()
            }],
            ..Default::default()
        };
        let diagnosis = diagnose_cluster_with_config(&cluster(), &artifacts, WINDOW_NS, config);
        format!("{:?}", diagnosis.candidates).contains("GPU")
    };
    assert!(sample(50));
    assert!(!sample(30), "a sample 40 ms away is outside a 30 ms window");
}
