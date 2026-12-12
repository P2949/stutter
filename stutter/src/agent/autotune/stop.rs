//! Remote autotune stop endpoint.

use super::{
    reap::{AutotuneReapStatus, claim_settlement, release_generation},
    state::{
        daemon_mode_from_agent_mode, daemon_state_for_agent_decision,
        daemon_state_for_autotune_stop, mark_agent_daemon_fault, replace_agent_daemon_state,
    },
    *,
};

pub(crate) async fn autotune_stop_handler(
    State(state): State<Arc<AgentState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    if let Err(status) =
        authorize_agent_privileged_operation(&headers, &state, PrivilegedOperation::ControlDaemon)
    {
        return status.into_response();
    }

    // The slot stays occupied while the controller settles, and a supervisor task, not this request, owns the join: a
    // request that is cancelled or times out cannot orphan the rollback, and a start cannot begin before it is recorded.
    let (generation, mode, join, stop_tx) = match claim_settlement(&state, false).await {
        Ok(claim) => claim,
        Err(AutotuneReapStatus::StillActive) => {
            return (
                StatusCode::CONFLICT,
                Json(ErrorResponse {
                    error: "an autotune stop is already settling".to_owned(),
                }),
            )
                .into_response();
        }
        Err(_) => {
            audit_agent_event(
                "remote-autotune-stop",
                true,
                0,
                "active_before_stop=false".to_owned(),
            );

            replace_agent_daemon_state(
                &state,
                daemon_state_for_agent_decision(
                    DaemonMode::Observe,
                    DaemonPhase::Disabled,
                    "autotune_stop_no_active_session",
                    "no remote autotune session was active",
                ),
            )
            .await;

            return Json(AutotuneStopResponse {
                status: "no_active_session".to_owned(),
                message: "no remote autotune session was active".to_owned(),
            })
            .into_response();
        }
    };

    let stop_mode = daemon_mode_from_agent_mode(&mode);
    let _ = stop_tx.send(());

    let (done_tx, done_rx) = oneshot::channel();
    let supervised = state.clone();
    tokio::spawn(async move {
        let response = settle_stop(&supervised, stop_mode, join.await).await;
        release_generation(&supervised, generation).await;
        let _ = done_tx.send(response);
    });
    match done_rx.await {
        Ok(response) => response,
        Err(_) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(ErrorResponse {
                error: "the autotune stop supervisor ended without a result".to_owned(),
            }),
        )
            .into_response(),
    }
}

async fn settle_stop(
    state: &AgentState,
    stop_mode: DaemonMode,
    joined: Result<
        anyhow::Result<crate::autotune::runtime::AutotuneControllerExit>,
        tokio::task::JoinError,
    >,
) -> axum::response::Response {
    match joined {
        Ok(Ok(exit)) => {
            audit_agent_event(
                "remote-autotune-stop",
                true,
                0,
                format!("active_before_stop=true reason={}", exit.reason),
            );

            replace_agent_daemon_state(state, daemon_state_for_autotune_stop(stop_mode, &exit))
                .await;

            Json(AutotuneStopResponse {
                status: "stopped".to_owned(),
                message: format!("remote autotune session stopped: {}", exit.reason),
            })
            .into_response()
        }
        Ok(Err(err)) => {
            audit_agent_event(
                "remote-autotune-stop",
                false,
                0,
                format!("active_before_stop=true error={err:#}"),
            );

            mark_agent_daemon_fault(
                state,
                stop_mode,
                "autotune_controller_failed",
                format!("autotune controller failed: {err:#}"),
            )
            .await;

            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("autotune controller failed: {err:#}"),
                }),
            )
                .into_response()
        }
        Err(err) => {
            audit_agent_event(
                "remote-autotune-stop",
                false,
                0,
                format!("active_before_stop=true join_error={err}"),
            );

            mark_agent_daemon_fault(
                state,
                stop_mode,
                "autotune_controller_join_failed",
                format!("autotune controller task join failed: {err}"),
            )
            .await;

            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(ErrorResponse {
                    error: format!("autotune controller task join failed: {err}"),
                }),
            )
                .into_response()
        }
    }
}
