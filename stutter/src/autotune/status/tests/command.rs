use super::{
    support::{kept_event, temp_dir},
    *,
};
use crate::daemon_policy::DaemonMode;

#[test]
fn load_autotune_status_prefers_daemon_state_snapshot_when_present() {
    let dir = temp_dir("prefers-daemon-state");
    let history_path = dir.join("history.jsonl");
    let event = kept_event();
    let mut file = fs::File::create(&history_path).unwrap();
    serde_json::to_writer(&mut file, &event).unwrap();
    file.write_all(b"\n").unwrap();

    let daemon_state_path = dir.join("daemon_state.json");
    let state = DaemonState {
        mode: DaemonMode::ApplyLowRisk,
        phase: DaemonPhase::Faulted,
        last_decision: Some(DaemonDecisionState {
            decision: "faulted".to_owned(),
            reason: "snapshot fault wins over history".to_owned(),
            unix_nanos: Some(300),
            diagnostic_current_raw_score_total: Some(42),
            candidate_count: None,
            top_denied_reason: None,
            planner: None,
            situation: None,
            focus_kind: None,
        }),
        faulted: Some(DaemonFaultState {
            reason: "snapshot fault wins over history".to_owned(),
            manual_restore_command: Some("stutter restore".to_owned()),
        }),
        ..DaemonState::default()
    };
    DaemonStateSnapshotWriter::new(&daemon_state_path)
        .write(&state)
        .unwrap();

    let status = load_autotune_status(&history_path).unwrap();

    assert_eq!(status.phase, "faulted");
    assert_eq!(status.mode, "ApplyLowRisk");
    assert_eq!(status.current_score, Some(42));
    assert_eq!(
        status.last_fault.as_deref(),
        Some("snapshot fault wins over history")
    );
    assert_eq!(status.active_profile, None);
    assert_eq!(status.history_path, daemon_state_path);
    assert!(status.kept_actions.is_empty());

    // Only what the ledger holds is in place.
    crate::autotune::kept_ledger::record_kept(
        &dir.join("kept-actions.json"),
        serde_json::from_value(serde_json::json!({
            "boot_id": stutter_core::boot::current_boot_id().unwrap(),
            "experiment_id": "experiment-1",
            "action_id": "cpu-affinity-profile:game",
            "candidate": "game-ccx",
            "rollback_token": { "kind": "cpu-affinity-restore-file", "restore_path": "/tmp/restore.json", "affected_tasks": 1 },
            "kept_unix_nanos": 7
        }))
        .unwrap(),
    )
    .unwrap();
    let kept = load_autotune_status(&history_path).unwrap().kept_actions;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].candidate_name, "game-ccx");
    assert_eq!(kept[0].action_kind, "cpu_affinity_profile");
    assert_eq!(kept[0].doubt, None);

    // An entry from another boot, or one never read back, is not shown as an ordinary kept change.
    for (field, value, doubt) in [
        (
            "boot_id",
            serde_json::json!("00000000-0000-0000-0000-000000000001"),
            "recorded before this boot",
        ),
        (
            "restore_acknowledged",
            serde_json::json!(true),
            "restore sent but never verified",
        ),
    ] {
        let ledger = dir.join("kept-actions.json");
        let original = fs::read(&ledger).unwrap();
        let mut changed: serde_json::Value = serde_json::from_slice(&original).unwrap();
        changed["entries"][0][field] = value;
        fs::write(&ledger, serde_json::to_vec(&changed).unwrap()).unwrap();
        let status = load_autotune_status(&history_path).unwrap();
        assert_eq!(status.kept_actions[0].doubt.as_deref(), Some(doubt));
        assert!(render_autotune_status_text(&status).contains(doubt));
        fs::write(&ledger, original).unwrap();
    }

    fs::remove_dir_all(dir).ok();
}

#[test]
fn command_reads_history_file_and_renders_text() {
    let dir = temp_dir("command-text");
    let path = dir.join("history.jsonl");
    let event = kept_event();
    let mut file = fs::File::create(&path).unwrap();
    serde_json::to_writer(&mut file, &event).unwrap();
    file.write_all(b"\n").unwrap();

    let status = load_autotune_status(&path).unwrap();

    assert_eq!(status.phase, "Cooldown");
    assert_eq!(
        status.active_profile.as_deref(),
        Some("game-main-suggested")
    );

    fs::remove_dir_all(dir).ok();
}

#[test]
fn the_panel_does_not_show_a_history_from_before_this_boot_as_current() {
    let dir = temp_dir("panel-stale");
    let history_path = dir.join("history.jsonl");
    let mut file = fs::File::create(&history_path).unwrap();
    serde_json::to_writer(&mut file, &kept_event()).unwrap();
    file.write_all(b"\n").unwrap();
    file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();

    let snapshot = crate::autotune::tui_panel::load_autotune_tui_panel_snapshot(
        &history_path,
        &dir.join("controller_journal.json"),
    );

    assert_eq!(snapshot.phase, "Cooldown (stale: written before this boot)");

    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_snapshot_whose_writer_is_gone_is_called_stale_and_a_live_writer_is_not() {
    let dir = temp_dir("stale-writer");
    let history_path = dir.join("history.jsonl");
    fs::write(&history_path, b"").unwrap();
    let path = dir.join("daemon_state.json");
    DaemonStateSnapshotWriter::new(&path)
        .naming_this_process()
        .write(&DaemonState::default())
        .unwrap();

    let live = load_autotune_status(&history_path).unwrap();
    assert!(!live.phase.contains("stale"), "{}", live.phase);

    // The same file, as if another process (the same pid, a different start time) had written it.
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let ticks = value["writer"]["start_ticks"].as_u64().unwrap();
    value["writer"]["start_ticks"] = serde_json::json!(ticks + 1);
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    let gone = load_autotune_status(&history_path).unwrap();
    assert!(
        gone.phase.ends_with("(stale: its writer has exited)"),
        "{}",
        gone.phase
    );

    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_snapshot_written_before_this_boot_is_called_stale_whatever_its_writer_says() {
    let dir = temp_dir("stale-boot");
    let history_path = dir.join("history.jsonl");
    fs::write(&history_path, b"").unwrap();
    let path = dir.join("daemon_state.json");
    DaemonStateSnapshotWriter::new(&path)
        .write(&DaemonState::default())
        .unwrap();
    let long_ago = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
    for file in [&path, &history_path] {
        fs::File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
    }

    let status = load_autotune_status(&history_path).unwrap();
    assert!(
        status.phase.ends_with("(stale: written before this boot)"),
        "{}",
        status.phase
    );

    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_snapshot_of_another_schema_is_reported_unusable_and_the_history_is_shown_instead() {
    let dir = temp_dir("schema-mismatch");
    let history_path = dir.join("history.jsonl");
    let mut file = fs::File::create(&history_path).unwrap();
    serde_json::to_writer(&mut file, &kept_event()).unwrap();
    file.write_all(b"\n").unwrap();
    let path = dir.join("daemon_state.json");
    DaemonStateSnapshotWriter::new(&path)
        .write(&DaemonState::default())
        .unwrap();
    let mut value: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    value["schema_version"] = serde_json::json!(u32::MAX);
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

    let status = load_autotune_status(&history_path).unwrap();
    assert!(
        status.last_decision.contains("is unusable"),
        "{}",
        status.last_decision
    );
    assert!(
        status.last_decision.contains("schema_version"),
        "{}",
        status.last_decision
    );
    // What follows is the history's own account, not a guess at the daemon's.
    assert_eq!(status.phase, "Cooldown");
    assert_eq!(status.history_path, history_path);

    fs::remove_dir_all(dir).ok();
}

#[test]
fn a_released_action_remembered_by_the_snapshot_is_not_reported_as_in_place() {
    let dir = temp_dir("released");
    let history_path = dir.join("history.jsonl");
    fs::write(&history_path, b"").unwrap();
    use crate::{actions::ActionId, daemon::state::DaemonWorkloadProfile};
    let profile = DaemonWorkloadProfile {
        workload_identity_hash: "w".to_owned(),
        workload_label: None,
        candidate_name: "game-ccx".to_owned(),
        action_id: ActionId::new("cpu-affinity-profile:game"),
        action_kind: "cpu_affinity_profile".to_owned(),
        safety_class: SafetyClass::ReversibleLowRisk,
        kept_unix_nanos: 7,
        last_validated_unix_nanos: None,
        diagnostic_baseline_raw_score_total: None,
        diagnostic_candidate_raw_score_total: None,
        score_delta: 0,
        confidence_milli: 0,
        environment: Default::default(),
        partition: Default::default(),
    };
    let state = DaemonState {
        profile_memory: crate::daemon::state::DaemonProfileMemory {
            profiles: vec![profile],
        },
        ..DaemonState::default()
    };
    DaemonStateSnapshotWriter::new(dir.join("daemon_state.json"))
        .write(&state)
        .unwrap();

    // The candidate memory lists it, the (empty) ledger does not: it has been released.
    assert_eq!(state.profile_memory.sorted_profiles().len(), 1);
    let status = load_autotune_status(&history_path).unwrap();
    assert!(status.kept_actions.is_empty(), "{:?}", status.kept_actions);

    fs::remove_dir_all(dir).ok();
}

/// Without a snapshot the history still has to say what is kept, and that it is from an earlier boot.
#[test]
fn a_history_fallback_shows_the_ledger_and_says_when_it_is_from_an_earlier_boot() {
    let dir = temp_dir("fallback-ledger");
    let history_path = dir.join("history.jsonl");
    fs::write(&history_path, b"").unwrap();
    fs::File::options()
        .write(true)
        .open(&history_path)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    crate::autotune::kept_ledger::record_kept(
        &dir.join("kept-actions.json"),
        serde_json::from_value(serde_json::json!({
            "boot_id": stutter_core::boot::current_boot_id().unwrap(),
            "experiment_id": "experiment-1",
            "action_id": "cpu-affinity-profile:game",
            "candidate": "game-ccx",
            "rollback_token": { "kind": "cpu-affinity-restore-file", "restore_path": "/tmp/restore.json", "affected_tasks": 1 },
            "kept_unix_nanos": 7
        }))
        .unwrap(),
    )
    .unwrap();

    let status = load_autotune_status(&history_path).unwrap();

    assert_eq!(status.kept_actions.len(), 1);
    assert!(
        status.phase.ends_with("(stale: written before this boot)"),
        "{}",
        status.phase
    );
    fs::remove_dir_all(dir).ok();
}
