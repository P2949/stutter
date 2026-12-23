use super::*;

#[tokio::test]
async fn autotune_start_rejects_request_above_candidate_window_cap() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    let response = autotune_start_handler(
        State(state.clone()),
        HeaderMap::new(),
        Json(AutotuneStartRequest {
            mode: "observe".to_owned(),
            watch_process: Some("Game.exe".to_owned()),
            tree_pid: None,
            profiles: None,
            config: None,
            duration_seconds: Some(121),
            decision_log: None,
            summary_ms: None,
            preset: None,
            hwmon: false,
            mangohud_log: None,
            auto_focus: false,
            focus_source: None,
            foreground_window: false,
            foreground_source: None,
            foreground_poll_ms: None,
            foreground_max_stale_ms: None,
            washout_seconds: None,
            washout_verify_interval_ms: None,
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(state.active_autotune.lock().await.is_none());
}

#[tokio::test]
async fn autotune_start_rejects_more_than_one_target() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    let response = autotune_start_handler(
        State(state.clone()),
        HeaderMap::new(),
        Json(AutotuneStartRequest {
            mode: "observe".to_owned(),
            watch_process: Some("Game.exe".to_owned()),
            tree_pid: Some(1234),
            profiles: None,
            config: None,
            duration_seconds: Some(30),
            decision_log: None,
            summary_ms: None,
            preset: None,
            hwmon: false,
            mangohud_log: None,
            auto_focus: false,
            focus_source: None,
            foreground_window: false,
            foreground_source: None,
            foreground_poll_ms: None,
            foreground_max_stale_ms: None,
            washout_seconds: None,
            washout_verify_interval_ms: None,
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(state.active_autotune.lock().await.is_none());
}

#[tokio::test]
async fn autotune_start_requires_target_selector() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    let response = autotune_start_handler(
        State(state.clone()),
        HeaderMap::new(),
        Json(AutotuneStartRequest {
            mode: "observe".to_owned(),
            watch_process: None,
            tree_pid: None,
            profiles: None,
            config: None,
            duration_seconds: Some(30),
            decision_log: None,
            summary_ms: None,
            preset: None,
            hwmon: false,
            mangohud_log: None,
            auto_focus: false,
            focus_source: None,
            foreground_window: false,
            foreground_source: None,
            foreground_poll_ms: None,
            foreground_max_stale_ms: None,
            washout_seconds: None,
            washout_verify_interval_ms: None,
        }),
    )
    .await
    .into_response();

    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    assert!(state.active_autotune.lock().await.is_none());
}

#[tokio::test]
async fn autotune_start_refuses_caller_selected_files() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    for field in ["config", "profiles", "decision_log", "mangohud_log"] {
        let request: AutotuneStartRequest = serde_json::from_value(serde_json::json!({
            "mode": "observe", "auto_focus": true, field: "/etc/passwd",
        }))
        .unwrap();
        let response =
            autotune_start_handler(State(state.clone()), HeaderMap::new(), Json(request))
                .await
                .into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{field}");
        assert!(state.active_autotune.lock().await.is_none());
    }
}

/// AR-02: the agent reads and writes files as itself, so a remote caller never names one.
#[tokio::test]
async fn autotune_start_refuses_every_caller_named_file_and_leaves_it_alone() {
    let dir = tempfile::tempdir().unwrap();
    let named = dir.path().join("sentinel");
    std::fs::write(&named, "untouched").unwrap();
    let path = || Some(named.to_str().unwrap().to_owned());
    for field in 0..4 {
        let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
        let mut request = autotune_request("observe");
        match field {
            0 => request.config = path(),
            1 => request.profiles = path(),
            2 => request.decision_log = path(),
            _ => request.mangohud_log = path(),
        }

        let response =
            autotune_start_handler(State(state.clone()), HeaderMap::new(), Json(request))
                .await
                .into_response();

        assert!(response.status().is_client_error(), "field {field}");
        assert!(state.active_autotune.lock().await.is_none());
        assert_eq!(std::fs::read_to_string(&named).unwrap(), "untouched");
    }
}
