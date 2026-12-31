//! A native completion is held against the attempt it claims before it is sealed.
use super::*;

#[test]
fn native_completion_must_match_the_frozen_attempt_before_sealing() {
    use crate::autotune::research::cyberpunk::{
        CyberpunkBenchmarkCompletion, CyberpunkProcessIdentity, CyberpunkScenario,
        NativeBenchmarkFile, NativeBenchmarkMetrics,
    };
    let (intent, schedule) = study(4);
    let slot = &schedule[0];
    let tool = intent
        .tools
        .iter()
        .find(|tool| tool.source == slot.arm)
        .unwrap();
    let native = CyberpunkBenchmarkCompletion {
        schema_version: 1,
        app_id: intent.app_id,
        build_id: intent.build_id,
        scene: CyberpunkScenario::BuiltinBenchmark,
        settings_sha256: "c".repeat(64),
        proton_source: slot.arm,
        proton_identity_sha256: tool.identity_sha256.clone(),
        process: CyberpunkProcessIdentity {
            pid: stutter_core::ids::Pid::new(1234),
            start_ticks: 1,
            uid: intent.uid,
            app_id: intent.app_id,
            build_id: intent.build_id,
            executable_sha256: intent.game_executable_sha256.clone(),
        },
        started_unix_nanos: 1,
        completed_unix_nanos: 2,
        result_directory: "result".into(),
        metrics: NativeBenchmarkMetrics {
            average_fps: 60.0,
            minimum_fps: None,
            maximum_fps: None,
        },
        context: None,
        loaded_runtime: Some(matched_runtime()),
        runtime_binding: Some(crate::autotune::research::loaded_runtime::RuntimeBinding::Matched),
        managed_capture: None,
        display_sha256: Some("9".repeat(64)),
        files: vec![NativeBenchmarkFile {
            path: "result/summary.json".into(),
            size_bytes: 10,
            sha256: "d".repeat(64),
        }],
    };
    let mut evidence = AttemptEvidenceV1 {
        identity: None,
        thermal: None,
        long_session: None,
        schema_version: 1,
        slot_index: slot.index,
        average_fps: 60.0,
        native_completion: Some(Box::new(native)),
    };
    assert!(evidence.validate_for(slot, &intent).is_ok());
    evidence
        .native_completion
        .as_mut()
        .unwrap()
        .proton_identity_sha256 = "e".repeat(64);
    assert!(evidence.validate_for(slot, &intent).is_err());
}
