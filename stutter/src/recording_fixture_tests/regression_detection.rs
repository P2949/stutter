use super::*;

#[test]
fn report_check_detects_regression_from_new_scored_task() {
    let mut baseline_dir = env::temp_dir();
    baseline_dir.push(format!(
        "stutter-test-check-baseline-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    let mut current_dir = env::temp_dir();
    current_dir.push(format!(
        "stutter-test-check-current-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));

    // Baseline: Create a recording with no tasks that have samples.
    // We'll just write an empty session file for simplicity.
    fs::create_dir_all(&baseline_dir).unwrap();
    let session_baseline = SessionFile {
        core: crate::recorder::SessionMetadataCore {
            schema_version: SESSION_SCHEMA_VERSION,
            run_name: Some("baseline".to_owned()),
            started_at: mk_dummy_time(),
            ended_at: mk_dummy_time(),
            monotonic_start_ns: Some(0),
            monotonic_end_ns: Some(1000),
            duration_ms: 1000,
            mangohud_start_offset: None,
            mangohud_first_frame_monotonic_ns: None,
            mangohud_first_frame_raw_elapsed_ms: None,
            metadata: SystemMetadata::default(),
            target_pids_max: 1024,
            active_target_pids_count: 0,
            active_expanded_tasks: vec![],
            interval_record_count: 0,
            intervals_dropped: 0,
            spike_events_retained_count: 0,
            spike_events_dropped_count: 0,
            spike_events_truncated: false,
            scx_event_count: 0,
            irq_event_count: 0,
            migration_event_count: Some(0),
            cpu_freq_sample_count: Some(0),
            gpu_sample_count: 0,
            frame_event_count: 0,
            block_io_event_count: 0,
            event_stream_write_errors: 0,
            alert_events_dropped_count: 0,
            alert_channel_closed_count: 0,
            first_event_stream_write_error: None,
            block_io_correlation_basis: "dev+sector".to_owned(),
            drop_counters: DropCountersSnapshot::default(),
            cpu_perf_sample_count: 0,
            cpu_perf_open_errors: 0,
            cpu_perf_read_errors: 0,
            cpu_perf_skipped_tasks: 0,
            cpu_perf_last_error: None,
            ..Default::default()
        },
        stop_reason: "manual".to_owned(),
        config: mk_dummy_config(),
        tasks: vec![],
        top_spikes: vec![],
    };
    let file = fs::File::create(baseline_dir.join("session.json")).unwrap();
    serde_json::to_writer(file, &session_baseline).unwrap();

    // Current: Use the minimal fixture which contains one TaskClass::Game task with p99_ns: 2000.
    write_minimal_recording_fixture(&current_dir);

    // Call check helper with 0.0 threshold. It should fail because 2000ns > 0.0ms.
    let result = report::check_percentile_regression(&baseline_dir, &current_dir, 0.0);
    assert!(result.is_err());
    let err_msg = format!("{:?}", result.err().unwrap());
    assert!(err_msg.contains("regression_check_failed"));

    // A baseline written under another session schema supports no verdict.
    let mut older = session_baseline.clone();
    older.core.schema_version = crate::recorder::ArtifactSchemaVersion::new(1);
    let file = fs::File::create(baseline_dir.join("session.json")).unwrap();
    serde_json::to_writer(file, &older).unwrap();
    let result = report::check_percentile_regression(&baseline_dir, &current_dir, 1e9);
    let err_msg = format!("{:?}", result.err().unwrap());
    assert!(err_msg.contains("session schemas differ"), "{err_msg}");

    let _ = fs::remove_dir_all(baseline_dir);
    let _ = fs::remove_dir_all(current_dir);
}

/// Two copies of one recording, the second changed by `change`, compared with a threshold nothing reaches.
fn check_after(change: impl FnOnce(&mut serde_json::Value)) -> Result<(), String> {
    let root = tempfile::tempdir().unwrap();
    let (baseline, current) = (root.path().join("baseline"), root.path().join("current"));
    write_minimal_recording_fixture(&baseline);
    write_minimal_recording_fixture(&current);
    let path = current.join("session.json");
    let mut session: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    change(&mut session);
    fs::write(&path, serde_json::to_vec(&session).unwrap()).unwrap();
    report::check_percentile_regression(&baseline, &current, 1e9).map_err(|error| error.to_string())
}

#[test]
fn a_run_that_cannot_be_compared_is_refused_rather_than_passed() {
    check_after(|_| {}).expect("two copies of one recording compare");
    let refused = |change: fn(&mut serde_json::Value), why: &str| {
        let error = check_after(change).unwrap_err();
        assert!(error.contains(why), "{why}: {error}");
    };
    refused(
        |s| s["workload_label"] = "another".into(),
        "workload_label differs",
    );
    refused(
        |s| s["route_label"] = "another".into(),
        "route_label differs",
    );
    refused(|s| s["intervals_dropped"] = 1.into(), "lost events");
    refused(
        |s| s["event_stream_write_errors"] = 1.into(),
        "of low quality",
    );
    refused(
        |s| s["metadata"]["cpu_possible"] = "0-127".into(),
        "different CPU hardware",
    );
    refused(|s| s["schema_version"] = 1.into(), "session schemas differ");
    refused(
        |s| s["duration_ms"] = (s["duration_ms"].as_u64().unwrap() * 3).into(),
        "more than twice as long",
    );
    check_after(|s| s["metadata"]["kernel_osrelease"] = "another".into())
        .expect("a kernel change is comparable");
}

#[test]
fn a_run_is_not_compared_with_itself_and_thresholds_must_be_finite_and_positive() {
    let root = tempfile::tempdir().unwrap();
    let run = root.path().join("run");
    write_minimal_recording_fixture(&run);
    let error = report::check_percentile_regression(&run, &run, 1e9).unwrap_err();
    assert!(error.to_string().contains("same run"), "{error}");
    for threshold in [f64::NAN, f64::INFINITY, -1.0] {
        let error = report::check_percentile_regression(&run, &run, threshold).unwrap_err();
        assert!(
            error.to_string().contains("finite and non-negative"),
            "{error}"
        );
    }
}
