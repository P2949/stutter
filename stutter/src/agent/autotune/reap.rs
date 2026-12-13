//! Remote autotune task reaping and the one settlement path both reaping and stopping use.

use super::{
    state::{
        daemon_mode_from_agent_mode, daemon_state_for_autotune_stop, mark_agent_daemon_fault,
        replace_agent_daemon_state,
    },
    *,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AutotuneReapStatus {
    NoActiveSession,
    StillActive,
    Completed,
    Failed,
}

pub(crate) type ControllerJoin =
    JoinHandle<anyhow::Result<crate::autotune::runtime::AutotuneControllerExit>>;

/// Take the join of the active controller to settle it, leaving the slot occupied so no new start can begin until the
/// settlement is recorded. `None` when there is nothing to settle, or another settlement already owns the join.
pub(crate) async fn claim_settlement(
    state: &AgentState,
    only_if_finished: bool,
) -> Result<(u64, String, ControllerJoin, oneshot::Sender<()>), AutotuneReapStatus> {
    let mut active = state.active_autotune.lock().await;
    let Some(handle) = active.as_mut() else {
        return Err(AutotuneReapStatus::NoActiveSession);
    };
    match handle.join.as_ref() {
        // A settlement is already under way: the slot stays occupied and the stop or reap is not repeated.
        None => return Err(AutotuneReapStatus::StillActive),
        Some(join) if only_if_finished && !join.is_finished() => {
            return Err(AutotuneReapStatus::StillActive);
        }
        Some(_) => {}
    }
    let join = handle.join.take().ok_or(AutotuneReapStatus::StillActive)?;
    // The stop signal is spent with the claim; a closed receiver is a controller that already ended.
    let (spare, _) = oneshot::channel();
    let stop_tx = std::mem::replace(&mut handle.stop_tx, spare);
    Ok((handle.generation, handle.mode.clone(), join, stop_tx))
}

/// Release the slot once the generation's settlement is recorded; a newer generation's slot is never touched.
pub(crate) async fn release_generation(state: &AgentState, generation: u64) {
    let mut active = state.active_autotune.lock().await;
    if active
        .as_ref()
        .is_some_and(|handle| handle.generation == generation && handle.join.is_none())
    {
        *active = None;
    }
}

pub(crate) async fn reap_finished_autotune(state: &Arc<AgentState>) -> AutotuneReapStatus {
    let (generation, mode, join, _stop) = match claim_settlement(state, true).await {
        Ok(claim) => claim,
        Err(status) => return status,
    };
    // The claim leaves the slot occupied until the settlement is recorded, so the settlement runs on a task of its own: a
    // request that is dropped while it waits (a disconnect or a timeout) cannot strand the slot with nobody left to release it.
    let owned = Arc::clone(state);
    tokio::spawn(async move { settle_finished(&owned, generation, mode, join).await })
        .await
        .unwrap_or(AutotuneReapStatus::Failed)
}

async fn settle_finished(
    state: &AgentState,
    generation: u64,
    mode: String,
    join: ControllerJoin,
) -> AutotuneReapStatus {
    let mode = daemon_mode_from_agent_mode(&mode);
    let status = match join.await {
        Ok(Ok(exit)) => {
            audit_agent_event(
                "remote-autotune-reap",
                true,
                0,
                format!("reason={}", exit.reason),
            );
            replace_agent_daemon_state(state, daemon_state_for_autotune_stop(mode, &exit)).await;
            AutotuneReapStatus::Completed
        }
        Ok(Err(err)) => {
            audit_agent_event("remote-autotune-reap", false, 0, format!("error={err:#}"));
            mark_agent_daemon_fault(
                state,
                mode,
                "autotune_controller_failed",
                format!("autotune controller failed: {err:#}"),
            )
            .await;
            AutotuneReapStatus::Failed
        }
        Err(err) => {
            audit_agent_event(
                "remote-autotune-reap",
                false,
                0,
                format!("join_error={err}"),
            );
            mark_agent_daemon_fault(
                state,
                mode,
                "autotune_controller_join_failed",
                format!("autotune controller task join failed: {err}"),
            )
            .await;
            AutotuneReapStatus::Failed
        }
    };
    release_generation(state, generation).await;
    status
}
