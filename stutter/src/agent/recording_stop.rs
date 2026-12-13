//! Stopping a recording: the stop is settled by a task of its own.

use super::{
    autotune::{
        daemon_state_for_agent_decision, mark_agent_daemon_fault, replace_agent_daemon_state,
    },
    *,
};

pub(crate) async fn stop_record_handler(
    State(state): State<Arc<AgentState>>,
    headers: HeaderMap,
) -> axum::response::Response {
    if let Err(status) =
        authorize_agent_privileged_operation(&headers, &state, PrivilegedOperation::StopRecording)
    {
        return status.into_response();
    }

    let handle = {
        let mut active = state.active_run.lock().await;
        let handle = active.take();
        if handle.is_some() {
            state
                .recording_settling
                .store(true, std::sync::atomic::Ordering::Release);
        }
        handle
    };

    // The stop is settled by a task of its own: if the HTTP request is dropped (a disconnect or a timeout) the recording
    // is still stopped, joined and audited, never left detached with its handle gone.
    let guard = handle.is_some().then(|| SettlingGuard(Arc::clone(&state)));
    let settled = async move {
        let response = settle_recording_stop(state, handle).await;
        drop(guard);
        response
    };
    match tokio::spawn(settled).await {
        Ok(response) => response,
        Err(error) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: format!("recording stop task failed: {error}"),
            }),
        )
            .into_response(),
    }
}

/// Clears `recording_settling` when the settling task ends, however it ends.
struct SettlingGuard(Arc<AgentState>);

impl Drop for SettlingGuard {
    fn drop(&mut self) {
        self.0
            .recording_settling
            .store(false, std::sync::atomic::Ordering::Release);
    }
}

async fn settle_recording_stop(
    state: Arc<AgentState>,
    handle: Option<RunHandle>,
) -> axum::response::Response {
    if let Some(handle) = handle {
        let _ = handle.stop_tx.send(());
        let run_id = handle.id.clone();
        match handle.join.await {
            Ok(Ok(_)) => {
                audit_agent_event("remote-record-stop", true, 0, format!("run_id={run_id}"));
                replace_agent_daemon_state(
                    &state,
                    daemon_state_for_agent_decision(
                        DaemonMode::Observe,
                        DaemonPhase::Disabled,
                        "record_stopped",
                        format!("run_id={run_id}"),
                    ),
                )
                .await;

                (
                    StatusCode::OK,
                    Json(StopRecordResponse {
                        run_id: Some(run_id),
                        status: "stopped".to_owned(),
                    }),
                )
                    .into_response()
            }
            Ok(Err(e)) => {
                audit_agent_event(
                    "remote-record-stop",
                    false,
                    0,
                    format!("run_id={run_id} error={e}"),
                );
                mark_agent_daemon_fault(
                    &state,
                    DaemonMode::Observe,
                    "record_failed",
                    format!("run_id={run_id} error={e}"),
                )
                .await;

                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!("recording failed: {e}"),
                    }),
                )
                    .into_response()
            }
            Err(e) => {
                audit_agent_event(
                    "remote-record-stop",
                    false,
                    0,
                    format!("run_id={run_id} join_error={e}"),
                );
                mark_agent_daemon_fault(
                    &state,
                    DaemonMode::Observe,
                    "record_join_failed",
                    format!("run_id={run_id} join_error={e}"),
                )
                .await;

                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorResponse {
                        error: format!("task join failed: {e}"),
                    }),
                )
                    .into_response()
            }
        }
    } else {
        // A duplicate stop must not publish Disabled over a recording that is being started or settled by someone else: only
        // when nothing is active and nothing is settling is there a state of this run to publish.
        let idle = state.active_run.lock().await.is_none()
            && !state
                .recording_settling
                .load(std::sync::atomic::Ordering::Acquire);
        if idle {
            replace_agent_daemon_state(
                &state,
                daemon_state_for_agent_decision(
                    DaemonMode::Observe,
                    DaemonPhase::Disabled,
                    "record_stop_no_active_run",
                    "no active recording run",
                ),
            )
            .await;
        }

        (
            StatusCode::OK,
            Json(StopRecordResponse {
                run_id: None,
                status: "no_active_run".to_owned(),
            }),
        )
            .into_response()
    }
}
