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
