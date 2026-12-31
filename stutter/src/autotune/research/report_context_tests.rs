//! The reported native context decides whether a campaign's runs are one comparable measurement.

use super::*;

#[test]
fn a_changed_or_missing_game_reported_context_is_not_a_consistent_comparison() {
    use super::super::super::{
        cyberpunk::{
            CyberpunkBenchmarkCompletion, CyberpunkProcessIdentity, CyberpunkScenario,
            NativeBenchmarkMetrics,
        },
        native_context::NativeContext,
    };
    let context = |preset: &str| NativeContext {
        game_version: Some("2.5".into()),
        preset_name: Some(preset.into()),
        gpu_name: Some("GPU".into()),
        upscaling_type: Some(2),
        ray_tracing_enabled: Some(true),
        frame_generation_type: Some(0),
        render_width: Some(1920),
        render_height: Some(1080),
        dynamic_resolution: Some(false),
        pacing: Some(crate::autotune::research::native_pacing::FramePacing::UNPACED),
        frame_count: 100,
        frame_stats: None,
    };
    let with = |index: u32, ctx: Option<NativeContext>| {
        let native = CyberpunkBenchmarkCompletion {
            schema_version: 1,
            app_id: 1_091_500,
            build_id: 7,
            scene: CyberpunkScenario::BuiltinBenchmark,
            settings_sha256: "c".repeat(64),
            proton_source: ProtonSource::Ge,
            proton_identity_sha256: "d".repeat(64),
            process: CyberpunkProcessIdentity {
                pid: stutter_core::ids::Pid::new(1234),
                start_ticks: 1,
                uid: 1000,
                app_id: 1_091_500,
                build_id: 7,
                executable_sha256: "e".repeat(64),
            },
            started_unix_nanos: 1,
            completed_unix_nanos: 2,
            result_directory: "result".into(),
            metrics: NativeBenchmarkMetrics {
                average_fps: 60.0,
                minimum_fps: None,
                maximum_fps: None,
            },
            context: ctx,
            loaded_runtime: Some(matched_runtime()),
            runtime_binding: Some(super::super::super::loaded_runtime::RuntimeBinding::Matched),
            managed_capture: None,
            display_sha256: Some("9".repeat(64)),
            files: vec![],
        };
        (
            index,
            AttemptEvidenceV1 {
                identity: None,
                thermal: crate::autotune::research::thermal::ThermalContext::steady_fixture(),
                long_session: None,
                schema_version: 1,
                slot_index: index,
                average_fps: 60.0,
                native_completion: Some(Box::new(native)),
            },
        )
    };
    let same: BTreeMap<_, _> = [
        with(0, Some(context("RayTracingUltra"))),
        with(1, Some(context("RayTracingUltra"))),
    ]
    .into();
    assert_eq!(context_state(&same), ContextState::Consistent);
    // The built-in benchmark is a fixed fly-through, so a run of another length is a scene that did not
    // repeat: 150 frames at the same FPS is half as long again, while 103 is within the real runs' spread.
    let with_frames = |frames: u64| {
        let mut map = same.clone();
        map.get_mut(&1)
            .unwrap()
            .native_completion
            .as_mut()
            .unwrap()
            .context
            .as_mut()
            .unwrap()
            .frame_count = frames;
        context_state(&map)
    };
    assert_eq!(with_frames(103), ContextState::Consistent);
    assert_eq!(with_frames(150), ContextState::Drifted);
    assert_eq!(with_frames(60), ContextState::Drifted);
    // The mapped runtime must be bound to the arm's own installation.
    use super::super::super::loaded_runtime::RuntimeBinding;
    let with_binding = |first: Option<RuntimeBinding>, second: Option<RuntimeBinding>| {
        let mut map = same.clone();
        map.get_mut(&0)
            .unwrap()
            .native_completion
            .as_mut()
            .unwrap()
            .runtime_binding = first;
        map.get_mut(&1)
            .unwrap()
            .native_completion
            .as_mut()
            .unwrap()
            .runtime_binding = second;
        context_state(&map)
    };
    let matched = Some(RuntimeBinding::Matched);
    assert_eq!(with_binding(matched, matched), ContextState::Consistent);
    assert_eq!(with_binding(matched, None), ContextState::Unproven);
    assert_eq!(with_binding(None, matched), ContextState::Unproven);
    assert_eq!(
        with_binding(matched, Some(RuntimeBinding::Unknown)),
        ContextState::Unproven
    );
    assert_eq!(
        with_binding(matched, Some(RuntimeBinding::Mismatched)),
        ContextState::Drifted
    );
    assert_eq!(
        with_binding(Some(RuntimeBinding::Mismatched), matched),
        ContextState::Drifted
    );
    // Attempts on different displays are drift; one that recorded none is not shown to match.
    let with_display = |second: Option<String>| {
        let mut map = same.clone();
        let native = map.get_mut(&1).unwrap().native_completion.as_mut().unwrap();
        native.display_sha256 = second;
        context_state(&map)
    };
    assert_eq!(with_display(Some("8".repeat(64))), ContextState::Drifted);
    assert_eq!(with_display(None), ContextState::Drifted);
    let mut unrecorded = same.clone();
    for item in unrecorded.values_mut() {
        item.native_completion.as_mut().unwrap().display_sha256 = None;
    }
    assert_eq!(context_state(&unrecorded), ContextState::Unproven);
    let drifted: BTreeMap<_, _> = [
        with(0, Some(context("RayTracingUltra"))),
        with(1, Some(context("Low"))),
    ]
    .into();
    assert_eq!(context_state(&drifted), ContextState::Drifted);
    let missing: BTreeMap<_, _> = [with(0, Some(context("RayTracingUltra"))), with(1, None)].into();
    assert_eq!(context_state(&missing), ContextState::Unproven);
    // Two reports that are both silent about a graphics field are not proven the same.
    let silent = |index: u32| {
        let mut hole = context("RayTracingUltra");
        hole.ray_tracing_enabled = None;
        with(index, Some(hole))
    };
    let both_silent: BTreeMap<_, _> = [silent(0), silent(1)].into();
    assert_eq!(context_state(&both_silent), ContextState::Unproven);
    // A single complete completion is consistent with itself; a single incomplete one is not.
    let alone: BTreeMap<_, _> = [with(0, Some(context("RayTracingUltra")))].into();
    assert_eq!(context_state(&alone), ContextState::Consistent);
    let alone_silent: BTreeMap<_, _> = [silent(0)].into();
    assert_eq!(context_state(&alone_silent), ContextState::Unproven);
    // A real difference is still drift even when another field is unreported.
    let mut hole = context("Low");
    hole.gpu_name = None;
    let drift_with_hole: BTreeMap<_, _> = [
        with(0, Some(context("RayTracingUltra"))),
        with(1, Some(hole)),
    ]
    .into();
    assert_eq!(context_state(&drift_with_hole), ContextState::Drifted);
}

#[test]
fn attempts_must_share_a_thermal_context_to_be_one_comparison() {
    use crate::autotune::research::{
        loaded_runtime::RuntimeBinding,
        thermal::{ThermalContext, ThermalReading},
    };
    let reading = |cpu, gpu| ThermalReading {
        cpu_mc: Some(cpu),
        gpu_mc: Some(gpu),
        ..Default::default()
    };
    let evidence =
        |start_of: &dyn Fn(u32) -> i32, end_cpu: i32| -> BTreeMap<u32, AttemptEvidenceV1> {
            (0..6u32)
                .map(|slot| {
                    let mut item =
                        crate::autotune::research::metric_plan::tests::item(slot, None, 60.0);
                    let native = item.native_completion.as_mut().unwrap();
                    native.runtime_binding = Some(RuntimeBinding::Matched);
                    item.thermal = Some(ThermalContext {
                        limit: ThermalReading::default(),
                        start: reading(start_of(slot), 48_000),
                        end: reading(end_cpu, 62_000),
                    });
                    (slot, item)
                })
                .collect()
        };
    // Starting within a few degrees of each other and ending cool: one comparison.
    let steady = evidence(&|slot| 55_000 + slot as i32 * 500, 72_000);
    assert_eq!(context_state(&steady), ContextState::Consistent);
    // One attempt began 25 degrees hotter than the rest.
    let hot = evidence(&|slot| if slot == 3 { 80_000 } else { 55_000 }, 72_000);
    assert_eq!(context_state(&hot), ContextState::Drifted);
    // Every attempt ended at a throttling temperature.
    let throttled = evidence(&|_| 55_000, 97_000);
    assert_eq!(context_state(&throttled), ContextState::Drifted);
    // Some attempts recorded a thermal context and one did not: not proven.
    let mut partial = evidence(&|_| 55_000, 72_000);
    partial.get_mut(&2).unwrap().thermal = None;
    assert_eq!(context_state(&partial), ContextState::Unproven);
}

/// An unknown runtime is not the same runtime, even beside another unknown one.
#[test]
fn an_attempt_whose_runtime_is_unknown_never_shares_a_context() {
    let (intent, schedule) = study(4);
    let mut known = valid_native_evidence(&intent, &schedule[0]);
    known.native_completion.as_mut().unwrap().loaded_runtime = Some(matched_runtime());
    let mut unknown = known.clone();
    unknown.slot_index = 1;
    unknown.native_completion.as_mut().unwrap().loaded_runtime = None;
    let mixed = BTreeMap::from([(0, known), (1, unknown.clone())]);
    assert!(!one_runtime_per_build(&mixed, None));
    assert!(!one_runtime_per_build(
        &BTreeMap::from([(1, unknown)]),
        None
    ));
}
