//! Autotune task lifecycle and reaping tests.

use super::{support::*, *};

#[tokio::test]
async fn completed_autotune_is_reaped_by_status() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    *state.active_autotune.lock().await = Some(completed_autotune_handle("suggest"));
    wait_for_finished_autotune(&state).await;

    let response = autotune_status_handler(State(state.clone()), HeaderMap::new())
        .await
        .into_response();
    let (status, autotune_status) = decode_autotune_status(response).await;

    assert_eq!(status, StatusCode::OK);
    assert!(!autotune_status.active);
    assert_eq!(autotune_status.mode, None);
    assert!(state.active_autotune.lock().await.is_none());

    let daemon_state = state.daemon_state.lock().await.clone();
    assert_eq!(daemon_state.phase, DaemonPhase::Disabled);
    assert_eq!(
        daemon_state
            .last_decision
            .as_ref()
            .map(|decision| decision.decision.as_str()),
        Some("autotune_stopped")
    );
}

#[tokio::test]
async fn completed_autotune_no_longer_blocks_new_session() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    *state.active_autotune.lock().await = Some(completed_autotune_handle("observe"));
    wait_for_finished_autotune(&state).await;

    let response = autotune_start_handler(
        State(state.clone()),
        HeaderMap::new(),
        Json(autotune_request("observe")),
    )
    .await
    .into_response();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&body);

    assert_eq!(status, StatusCode::OK, "body={body}");
    assert!(body.contains("\"status\":\"started\""), "body={body}");

    if let Some(handle) = state.active_autotune.lock().await.take() {
        let _ = handle.stop_tx.send(());
        let join = handle.join.unwrap();
        join.abort();
        let _ = join.await;
    }
}

#[tokio::test]
async fn failed_autotune_join_marks_daemon_failed_and_degraded() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    *state.active_autotune.lock().await = Some(panicking_autotune_handle("suggest"));
    wait_for_finished_autotune(&state).await;

    let response = daemon_status_handler(State(state.clone()), HeaderMap::new())
        .await
        .into_response();

    assert_eq!(response.status(), StatusCode::OK);
    assert!(state.active_autotune.lock().await.is_none());

    let daemon_state = state.daemon_state.lock().await.clone();
    assert_eq!(daemon_state.phase, DaemonPhase::Faulted);
    assert!(daemon_state.faulted.is_some());
    assert!(!daemon_state.degraded.is_empty());
    assert_eq!(
        daemon_state
            .last_decision
            .as_ref()
            .map(|decision| decision.decision.as_str()),
        Some("autotune_controller_join_failed")
    );
}

#[tokio::test]
async fn autotune_reaper_reports_still_active_without_clearing_handle() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    *state.active_autotune.lock().await = Some(test_autotune_handle());

    assert_eq!(
        reap_finished_autotune(&state).await,
        AutotuneReapStatus::StillActive
    );
    let handle = state.active_autotune.lock().await.take().unwrap();
    let _ = handle.stop_tx.send(());
    let _ = handle.join.unwrap().await;
}

async fn decode_autotune_status(
    response: axum::response::Response,
) -> (StatusCode, crate::remote::AutotuneStatusResponse) {
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let status_body = serde_json::from_slice(&body).unwrap();
    (status, status_body)
}

fn completed_autotune_handle(mode: &str) -> AutotuneControllerHandle {
    let (stop_tx, _stop_rx) = tokio::sync::oneshot::channel();
    AutotuneControllerHandle {
        mode: mode.to_owned(),
        watch_process: Some("Game.exe".to_owned()),
        tree_pid: None,
        started_unix_nanos: crate::audit::unix_nanos_now(),
        stop_tx,
        generation: 1,
        join: Some(tokio::spawn(async {
            Ok::<crate::autotune::runtime::AutotuneControllerExit, anyhow::Error>(
                crate::autotune::runtime::AutotuneControllerExit {
                    reason: "completed".to_owned(),
                    last_decision: None,
                },
            )
        })),
    }
}

fn panicking_autotune_handle(mode: &str) -> AutotuneControllerHandle {
    let (stop_tx, _stop_rx) = tokio::sync::oneshot::channel();
    AutotuneControllerHandle {
        mode: mode.to_owned(),
        watch_process: Some("Game.exe".to_owned()),
        tree_pid: None,
        started_unix_nanos: crate::audit::unix_nanos_now(),
        stop_tx,
        generation: 1,
        join: Some(tokio::spawn(async {
            let should_panic = true;
            if should_panic {
                panic!("autotune task panicked");
            }
            Ok::<crate::autotune::runtime::AutotuneControllerExit, anyhow::Error>(
                crate::autotune::runtime::AutotuneControllerExit {
                    reason: "unreachable".to_owned(),
                    last_decision: None,
                },
            )
        })),
    }
}

async fn wait_for_finished_autotune(state: &AgentState) {
    for _ in 0..100 {
        let finished = state
            .active_autotune
            .lock()
            .await
            .as_ref()
            .is_some_and(|handle| handle.join.as_ref().is_some_and(|join| join.is_finished()));
        if finished {
            return;
        }
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    panic!("autotune task did not finish");
}

fn parked_handle(generation: u64) -> (AutotuneControllerHandle, tokio::sync::oneshot::Sender<()>) {
    // A controller that ends only when told to, and then takes its time rolling back.
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let handle = AutotuneControllerHandle {
        mode: "observe".to_owned(),
        watch_process: None,
        tree_pid: None,
        started_unix_nanos: crate::audit::unix_nanos_now(),
        stop_tx,
        generation,
        join: Some(tokio::spawn(async move {
            let _ = stop_rx.await;
            let _ = release_rx.await;
            Ok::<crate::autotune::runtime::AutotuneControllerExit, anyhow::Error>(
                crate::autotune::runtime::AutotuneControllerExit {
                    reason: "rolled back".to_owned(),
                    last_decision: None,
                },
            )
        })),
    };
    (handle, release_tx)
}

#[tokio::test]
async fn a_cancelled_stop_request_still_settles_and_a_start_waits_for_it() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    let (handle, release) = parked_handle(7);
    *state.active_autotune.lock().await = Some(handle);

    let request = tokio::spawn({
        let state = state.clone();
        async move { claim_and_stop(state).await }
    });
    // The stop is under way; the HTTP request is then cancelled.
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    request.abort();
    let _ = request.await;

    // The old controller is still rolling back: the slot is occupied, so nothing new may start, and a second stop does
    // not claim the join again.
    {
        let active = state.active_autotune.lock().await;
        let handle = active
            .as_ref()
            .expect("the slot stays occupied while settling");
        assert!(handle.join.is_none() && handle.generation == 7);
    }
    assert_eq!(
        reap_finished_autotune(&state).await,
        AutotuneReapStatus::StillActive
    );

    release.send(()).unwrap();
    for _ in 0..200 {
        if state.active_autotune.lock().await.is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        state.active_autotune.lock().await.is_none(),
        "the supervisor, not the cancelled request, released the slot"
    );
}

#[tokio::test]
async fn an_old_generations_settlement_never_clears_a_newer_slot() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    let (newer, _release) = parked_handle(9);
    *state.active_autotune.lock().await = Some(newer);
    // The older generation (3) finishing late must leave generation 9 alone; so must a generation whose join is still held.
    crate::agent::autotune::release_generation(&state, 3).await;
    assert!(state.active_autotune.lock().await.is_some());
    crate::agent::autotune::release_generation(&state, 9).await;
    assert!(
        state.active_autotune.lock().await.is_some(),
        "a generation that still holds its join is not settled"
    );
    let handle = state.active_autotune.lock().await.take().unwrap();
    let _ = handle.stop_tx.send(());
    handle.join.unwrap().abort();
}

async fn claim_and_stop(state: Arc<AgentState>) {
    let _ = autotune_stop_handler(State(state), HeaderMap::new())
        .await
        .into_response();
}

/// A45-13: a request dropped while its reap waits (here on the daemon-state lock) cannot strand the slot: the settlement
/// runs on a task of its own and still records itself and releases the generation.
#[tokio::test]
async fn a_reap_whose_request_is_dropped_still_settles_and_releases_the_slot() {
    let state = Arc::new(test_agent_state("127.0.0.1:0".parse().unwrap(), None));
    *state.active_autotune.lock().await = Some(completed_autotune_handle("suggest"));
    wait_for_finished_autotune(&state).await;

    let held = state.daemon_state.lock().await;
    let request = tokio::spawn({
        let state = Arc::clone(&state);
        async move { reap_finished_autotune(&state).await }
    });
    // The claim has been taken (the slot is occupied with no join) and the settlement is waiting on the lock.
    for _ in 0..200 {
        let claimed = state
            .active_autotune
            .lock()
            .await
            .as_ref()
            .is_some_and(|handle| handle.join.is_none());
        if claimed {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    request.abort();
    drop(held);
    for _ in 0..200 {
        if state.active_autotune.lock().await.is_none() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("the slot stayed occupied after the request was dropped");
}
