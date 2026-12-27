use super::*;
use crate::autotune::{
    objective::{MINIMUM_RUNNABLE_SAMPLES, ObjectiveSignals},
    observation::AutotuneObservation,
};

fn focused(kind: FocusGroupKind, signals: ObjectiveSignals) -> AutotuneObservation {
    AutotuneObservation {
        target_present: true,
        target_root_pid: Some(1234),
        active_target_count: 1,
        focus_kind: Some(kind),
        focus_confidence: 0.92,
        focus_roots: vec![1234],
        objective_signals: signals,
        recent_diagnoses: Vec::new(),
        ..AutotuneObservation::default()
    }
}

#[test]
fn stable_runnable_latency_is_scheduler_pressure_without_any_diagnosis() {
    let observation = focused(
        FocusGroupKind::Game,
        ObjectiveSignals {
            runnable_latency_p99_ns: Some(3_000_000),
            runnable_samples: Some(MINIMUM_RUNNABLE_SAMPLES),
            ..ObjectiveSignals::default()
        },
    );
    let classification = classify_situation(&observation);
    assert_eq!(
        classification.primary,
        SituationKind::GameCpuSchedulerPressure
    );
    assert!(
        classification
            .reason_codes
            .contains(&"direct_pressure_scheduler".to_owned())
    );
}

#[test]
fn too_few_or_too_fast_runnable_samples_create_no_pressure() {
    for (p99, samples) in [
        (3_000_000, MINIMUM_RUNNABLE_SAMPLES - 1),
        (1_999_999, MINIMUM_RUNNABLE_SAMPLES),
    ] {
        let observation = focused(
            FocusGroupKind::Game,
            ObjectiveSignals {
                runnable_latency_p99_ns: Some(p99),
                runnable_samples: Some(samples),
                ..ObjectiveSignals::default()
            },
        );
        assert_eq!(
            classify_situation(&observation).primary,
            SituationKind::GameFocused
        );
    }
}

#[test]
fn each_direct_signal_creates_its_pressure_without_diagnosis() {
    let cases = [
        (
            FocusGroupKind::Game,
            ObjectiveSignals {
                gpu_busy_percent: Some(96),
                ..ObjectiveSignals::default()
            },
            SituationKind::GameGpuBound,
        ),
        (
            FocusGroupKind::Browser,
            ObjectiveSignals {
                gpu_power_limited: Some(true),
                ..ObjectiveSignals::default()
            },
            SituationKind::BrowserGpuVideo,
        ),
        (
            FocusGroupKind::Desktop,
            ObjectiveSignals {
                block_io_overlap_count: Some(3),
                ..ObjectiveSignals::default()
            },
            SituationKind::IoPressure,
        ),
        (
            FocusGroupKind::Desktop,
            ObjectiveSignals {
                irq_overlap_count: Some(3),
                ..ObjectiveSignals::default()
            },
            SituationKind::IrqPressure,
        ),
        (
            FocusGroupKind::Desktop,
            ObjectiveSignals {
                swap_activity_events: Some(4),
                ..ObjectiveSignals::default()
            },
            SituationKind::MemoryPressure,
        ),
        (
            FocusGroupKind::Game,
            ObjectiveSignals {
                cpu_power_limited: Some(true),
                ..ObjectiveSignals::default()
            },
            SituationKind::ThermalOrPowerLimit,
        ),
        (
            FocusGroupKind::Game,
            ObjectiveSignals {
                thermal_degraded: Some(true),
                ..ObjectiveSignals::default()
            },
            SituationKind::ThermalOrPowerLimit,
        ),
    ];
    for (focus, signals, expected) in cases {
        let observation = focused(focus, signals);
        assert!(observation.recent_diagnoses.is_empty());
        assert_eq!(classify_situation(&observation).primary, expected);
    }
}

#[test]
fn a_diagnosis_may_corroborate_but_is_not_required() {
    let mut observation = focused(
        FocusGroupKind::Game,
        ObjectiveSignals {
            runnable_latency_p99_ns: Some(3_000_000),
            runnable_samples: Some(MINIMUM_RUNNABLE_SAMPLES),
            irq_overlap_count: Some(1),
            gpu_busy_percent: Some(96),
            ..ObjectiveSignals::default()
        },
    );
    let direct = classify_situation(&observation).primary;
    assert_eq!(direct, SituationKind::GameCpuSchedulerPressure);
    observation.recent_diagnoses = vec![crate::diagnosis::LiveDiagnosisEntry {
        attributed: Default::default(),
        elapsed_ms: 1,
        cause: StutterCause::GameThreadSchedulerDelay,
        confidence: Confidence::High,
        anchor_class: TaskClass::GameRenderThread,
        anchor_comm: "game".to_owned(),
        evidence: Vec::new(),
    }];
    let corroborated = classify_situation(&observation);
    assert_eq!(corroborated.primary, direct);
    assert!(corroborated.confidence >= 0.90);
}

#[test]
fn a_device_diagnosis_without_its_attribution_chain_establishes_nothing() {
    use crate::{
        diagnosis::{Confidence, LiveDiagnosisEntry, StutterCause},
        process_tree::TaskClass,
    };
    let diagnosed = |attributed: Vec<StutterCause>| {
        let mut observation = focused(FocusGroupKind::Game, ObjectiveSignals::default());
        observation.recent_diagnoses = vec![LiveDiagnosisEntry {
            elapsed_ms: 100,
            cause: StutterCause::GpuBoundCandidate,
            confidence: Confidence::High,
            anchor_class: TaskClass::Unknown,
            anchor_comm: "target".to_owned(),
            evidence: Vec::new(),
            attributed,
        }];
        classify_situation(&observation).primary
    };
    assert_ne!(diagnosed(Vec::new()), SituationKind::GameGpuBound);
    assert_eq!(
        diagnosed(vec![StutterCause::GpuBoundCandidate]),
        SituationKind::GameGpuBound
    );
}
