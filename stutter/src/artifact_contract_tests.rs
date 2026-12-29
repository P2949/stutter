use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use crate::{
    artifacts::{ArtifactKind, ArtifactSelection, artifact_file_name},
    recorder::{MetadataFile, SESSION_SCHEMA_VERSION},
    report, session_io, test_fixture_builder, validate,
};

fn temp_dir(name: &str) -> PathBuf {
    let mut dir = std::env::temp_dir();
    dir.push(format!(
        "stutter-artifact-contract-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_corpus(name: &str) -> PathBuf {
    let root = temp_dir(name);
    test_fixture_builder::write_validation_corpus(&root).unwrap();
    root
}

fn write_json_pretty<T: serde::Serialize>(path: impl AsRef<Path>, value: &T) {
    let file = fs::File::create(path).unwrap();
    serde_json::to_writer_pretty(file, value).unwrap();
}

fn read_json(path: impl AsRef<Path>) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn assert_object_has_keys(value: &Value, keys: &[&str]) {
    let object = value.as_object().unwrap();
    for key in keys {
        assert!(object.contains_key(*key), "missing key {key}: {value:#}");
    }
}

fn non_empty_line_count(path: impl AsRef<Path>) -> u64 {
    let path = path.as_ref();
    if !path.exists() {
        return 0;
    }
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count() as u64
}

#[test]
fn analysis_json_has_stable_top_level_contract() {
    let path = test_fixture_builder::fixture_path("clean_run");
    let analysis = report::build_report_analysis(&path, 10, 5, None).unwrap();
    let value = serde_json::to_value(&analysis).unwrap();

    assert_object_has_keys(
        &value,
        &[
            "session",
            "cluster_analysis",
            "frame_diagnoses",
            "pressure_timeline",
            "artifacts_summary",
            "data_quality",
            "direct_scanout",
            "dmabuf_path",
            "gpu_engine_activity",
            "display_path_diagnosis",
        ],
    );

    assert_object_has_keys(
        value.get("data_quality").unwrap(),
        &[
            "level",
            "reasons",
            "missing_optional_files",
            "validation_errors",
            "validation_warnings",
            "schema_version",
            "expected_schema_version",
            "event_stream_write_errors",
            "spike_events_truncated",
            "spike_events_retained_count",
            "spike_events_dropped_count",
            "interval_record_count",
            "active_target_pids_count",
            "drop_counters_nonzero",
            "percentile_scope_counts",
            "block_io_correlation_basis",
            "frame_timestamp_alignment",
            "cpu_perf_requested",
            "cpu_perf_open_errors",
            "cpu_perf_read_errors",
            "cpu_perf_skipped_tasks",
        ],
    );
}

#[test]
fn old_session_schema_warns_not_errors() {
    let root = write_corpus("old-schema");
    let dir = root.join("old_schema_warning");

    let validation = session_io::validate_run_dir(&dir).unwrap();
    assert!(validation.errors.is_empty(), "{:?}", validation.errors);
    assert!(
        validation
            .warnings
            .iter()
            .any(|warning| warning.contains("older than current")),
        "warnings={:?}",
        validation.warnings
    );

    let analysis = report::build_report_analysis(&dir, 10, 5, None).unwrap();
    assert_eq!(
        analysis.data_quality.schema_version,
        SESSION_SCHEMA_VERSION - 1
    );
    assert_eq!(
        analysis.data_quality.expected_schema_version,
        SESSION_SCHEMA_VERSION
    );
    assert!(
        analysis
            .data_quality
            .validation_warnings
            .iter()
            .any(|warning| warning.contains("older than current")),
        "warnings={:?}",
        analysis.data_quality.validation_warnings
    );

    fs::remove_dir_all(root).ok();
}

#[test]
fn newer_session_schema_errors() {
    let root = write_corpus("newer-schema");
    let dir = root.join("clean_run");

    let mut session = session_io::load_session(&dir).unwrap();
    session.core.schema_version = SESSION_SCHEMA_VERSION + 1;
    write_json_pretty(
        dir.join(artifact_file_name(ArtifactKind::Session)),
        &session,
    );

    let metadata = MetadataFile {
        core: session.core.clone(),
    };
    write_json_pretty(
        dir.join(artifact_file_name(ArtifactKind::Metadata)),
        &metadata,
    );

    let validation = session_io::validate_run_dir(&dir).unwrap();
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.contains("newer than current")),
        "errors={:?}",
        validation.errors
    );

    let output = validate::validate_run_for_command(&dir, false);
    assert!(!output.passed);

    fs::remove_dir_all(root).ok();
}

#[test]
fn metadata_session_count_mismatch_warns() {
    let root = write_corpus("count-mismatch");
    let dir = root.join("clean_run");

    let session = session_io::load_session(&dir).unwrap();
    let metadata = MetadataFile {
        core: {
            let mut core = session.core.clone();
            core.spike_events_retained_count = session.core.spike_events_retained_count + 1;
            core
        },
    };
    write_json_pretty(
        dir.join(artifact_file_name(ArtifactKind::Metadata)),
        &metadata,
    );

    let artifacts = session_io::load_run_artifacts(&dir, ArtifactSelection::report()).unwrap();
    assert!(
        artifacts
            .validation
            .warnings
            .iter()
            .any(|warning| warning.contains("spike count mismatch")),
        "warnings={:?}",
        artifacts.validation.warnings
    );

    fs::remove_dir_all(root).ok();
}

#[test]
fn present_invalid_ndjson_errors() {
    let root = write_corpus("invalid-ndjson");
    let dir = root.join("clean_run");
    fs::write(
        dir.join(artifact_file_name(ArtifactKind::Interval)),
        "invalid json\n",
    )
    .unwrap();

    let validation = session_io::validate_run_dir(&dir).unwrap();
    assert!(
        validation
            .errors
            .iter()
            .any(|error| error.contains("interval.json invalid")),
        "errors={:?}",
        validation.errors
    );

    fs::remove_dir_all(root).ok();
}

#[test]
fn docs_example_artifacts_validate() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("docs")
        .join("examples")
        .join("artifacts")
        .join(format!("v{}", SESSION_SCHEMA_VERSION));

    let mut validated_any = false;
    for entry in fs::read_dir(&root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }

        let validation = session_io::validate_run_dir(&path).unwrap();
        assert!(
            validation.errors.is_empty(),
            "{} errors: {:?}",
            path.display(),
            validation.errors
        );

        let analysis = report::build_report_analysis(&path, 10, 5, None).unwrap();
        assert!(
            analysis.data_quality.validation_errors.is_empty(),
            "{} validation errors: {:?}",
            path.display(),
            analysis.data_quality.validation_errors
        );
        serde_json::to_value(&analysis).unwrap();

        let session = session_io::load_session(&path).unwrap();
        assert_eq!(
            session.core.interval_record_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::Interval))),
            "{} interval count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.spike_events_retained_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::SpikeEvents))),
            "{} spike count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.gpu_sample_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::GpuSamples))),
            "{} gpu sample count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.block_io_event_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::BlockIoEvents))),
            "{} block io count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.kms_flip_event_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::KmsFlipEvents))),
            "{} KMS flip count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.drm_fence_event_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::DrmFenceEvents))),
            "{} DRM fence count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.wayland_presentation_event_count,
            non_empty_line_count(
                path.join(artifact_file_name(ArtifactKind::WaylandPresentationEvents))
            ),
            "{} Wayland presentation count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.dmabuf_event_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::DmaBufEvents))),
            "{} DMABUF count mismatch",
            path.display()
        );
        assert_eq!(
            session.core.gpu_engine_sample_count,
            non_empty_line_count(path.join(artifact_file_name(ArtifactKind::GpuEngineSamples))),
            "{} GPU engine sample count mismatch",
            path.display()
        );
        let frame_count = if path.join("frame_correlation.json").exists() {
            non_empty_line_count(path.join("frame_correlation.json"))
        } else {
            non_empty_line_count(path.join("frame_events.json"))
        };
        assert_eq!(
            session.core.frame_event_count,
            frame_count,
            "{} frame count mismatch",
            path.display()
        );

        let metadata = read_json(path.join(artifact_file_name(ArtifactKind::Metadata)));
        assert_eq!(
            metadata
                .get("spike_events_retained_count")
                .and_then(Value::as_u64),
            Some(session.core.spike_events_retained_count),
            "{} metadata spike count mismatch",
            path.display()
        );

        validated_any = true;
    }

    assert!(
        validated_any,
        "no public examples found in {}",
        root.display()
    );
}

#[test]
fn an_unknown_enum_value_in_a_session_is_refused_not_mapped() {
    let root = write_corpus("unknown-value");
    let path = root
        .join("clean_run")
        .join(artifact_file_name(ArtifactKind::Session));
    let mut session: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(session["tasks"][0]["class"].is_string(), "{session}");
    session["tasks"][0]["class"] = "NotAClass".into();
    write_json_pretty(&path, &session);

    let error = session_io::load_session(&root.join("clean_run")).unwrap_err();

    assert!(format!("{error:#}").contains("NotAClass"), "{error:#}");
    fs::remove_dir_all(root).ok();
}

#[test]
fn a_stored_frame_time_of_zero_or_less_is_left_out_and_reported() {
    let root = write_corpus("negative-frames");
    let dir = root.join("clean_run");
    fs::write(
        dir.join(artifact_file_name(ArtifactKind::FrameEvents)),
        "{\"elapsed_ms\":1,\"frametime_ms\":-5.0}\n{\"elapsed_ms\":2,\"frametime_ms\":0.0}\n\
         {\"elapsed_ms\":3,\"frametime_ms\":16.6}\n",
    )
    .unwrap();

    let run = session_io::load_run_artifacts(&dir, ArtifactSelection::report()).unwrap();

    assert_eq!(run.frame_events.len(), 1);
    assert!(
        run.validation
            .warnings
            .iter()
            .any(|warning| warning.starts_with("2 stored frames")),
        "{:?}",
        run.validation.warnings
    );
    fs::remove_dir_all(root).ok();
}
