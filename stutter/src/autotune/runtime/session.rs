//! Autotune controller session loop and shutdown result handling.

use std::{sync::Arc, time::Duration};

use tokio::sync::{mpsc, oneshot};

use crate::{
    autotune::runtime::{
        AutotuneDecisionStreamEntry, AutotuneRuntime, AutotuneRuntimeConfig,
        monitor_pause::{self, PausableMonitor},
        validate_runtime_config,
        worker::{maybe_spawn_privileged_worker, warn_if_unmanaged_privileged_worker_missing},
    },
    config::model::MonitorConfig,
    session_events::MonitorEvent,
};

#[derive(Debug)]
pub struct AutotuneControllerExit {
    pub reason: String,
    pub last_decision: Option<AutotuneDecisionStreamEntry>,
}

pub async fn run_autotune_controller_session(
    monitor_config: Arc<MonitorConfig>,
    runtime_config: AutotuneRuntimeConfig,
    external_stop: Option<oneshot::Receiver<()>>,
    duration: Option<Duration>,
) -> anyhow::Result<AutotuneControllerExit> {
    validate_runtime_config(&runtime_config).map_err(anyhow::Error::new)?;
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let mut runtime = AutotuneRuntime::new(runtime_config);
    let (research_tx, mut research_rx) = mpsc::channel(8);
    let _research_server = match &runtime.config().daemon_config.autotune.research_socket_dir {
        Some(dir) => Some(super::research_control::ResearchServer::bind(dir, research_tx).await?),
        None => {
            drop(research_tx);
            None
        }
    };
    let mut research_coordinator = Some(super::research_control::ResearchCoordinator::new(
        runtime
            .config()
            .daemon_config
            .autotune
            .research_campaign_dir
            .clone(),
        None,
        "BlockedHostIdentity",
    ));
    if let Some(coordinator) = research_coordinator.as_mut() {
        coordinator.set_study_dir(
            runtime
                .config()
                .daemon_config
                .autotune
                .research_study_dir
                .clone(),
        );
        coordinator.confirm_study_filesystem(
            runtime
                .config()
                .daemon_config
                .autotune
                .research_study_root_filesystem
                .as_deref(),
        );
        coordinator.set_steamapps_dir(
            runtime
                .config()
                .daemon_config
                .autotune
                .research_steamapps_dir
                .clone(),
        );
        coordinator.set_control_socket_dir(
            runtime
                .config()
                .daemon_config
                .autotune
                .research_socket_dir
                .clone(),
        );
        coordinator.set_proton_manifest(
            runtime
                .config()
                .daemon_config
                .autotune
                .research_proton_manifest
                .clone(),
        );
        coordinator.set_host_factory(Some(super::research_control::select_host_factory(
            &runtime.config().daemon_config.autotune,
        )));
        coordinator.set_recovery_factory(super::research_control::select_recovery_factory(
            &runtime.config().daemon_config.autotune,
        ));
        coordinator.set_historical_factory(super::research_control::select_historical_factory(
            &runtime.config().daemon_config.autotune,
        ));
        // The child-study funnel mode: absent unless explicitly enabled, so the flat schedule is the
        // default.
        coordinator.set_funnel_builder(super::research_control::select_funnel_builder(
            &runtime.config().daemon_config.autotune,
        ));
        coordinator.set_settlement_socket(
            runtime
                .config()
                .daemon_config
                .autotune
                .privileged_worker_socket
                .clone()
                .or_else(|| crate::daemon::privilege::default_privileged_worker_socket_path().ok()),
        );
    }
    let mut research_work: Option<tokio::task::JoinHandle<_>> = None;
    #[cfg(feature = "wayland-probe")]
    let mut research_idle = super::super::research::desktop_idle::DesktopIdleMonitor::new();
    let (host_context_tx, mut host_context_rx) = mpsc::channel(1);
    let (recovery_tx, mut recovery_rx) = mpsc::channel(1);
    // The refresh stops once a campaign no longer needs it, and starts again when retirement makes the controller need fresh
    // facts for a new admission (Audit 35); each run is its own generation, so nothing an earlier run queued is used (Audit 36).
    let mut host_context_refresh = super::session_host_refresh::HostRefresh::new(
        runtime
            .config()
            .daemon_config
            .autotune
            .research_socket_dir
            .is_some()
            .then_some(host_context_tx),
    );
    let refresh_context = runtime.config().clone();
    host_context_refresh.start(|generation, sender| {
        spawn_host_context_refresh(refresh_context.clone(), sender, generation)
    });
    warn_if_unmanaged_privileged_worker_missing(runtime.config())?;
    let mut worker_handle = maybe_spawn_privileged_worker(runtime.config())?;
    let mut event_loop_iterations = 0u64;
    let mut research_deadline_tick = tokio::time::interval(Duration::from_secs(1));
    research_deadline_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let (stop_task, _stop_tx_guard) = if duration.is_some() || external_stop.is_some() {
        (
            Some(tokio::spawn(async move {
                match (duration, external_stop) {
                    (Some(duration), Some(mut external_stop)) => {
                        tokio::select! {
                            _ = tokio::time::sleep(duration) => {}
                            _ = &mut external_stop => {}
                        }
                    }
                    (Some(duration), None) => {
                        tokio::time::sleep(duration).await;
                    }
                    (None, Some(mut external_stop)) => {
                        let _ = (&mut external_stop).await;
                    }
                    (None, None) => {}
                }
                let _ = stop_tx.send(());
            })),
            None,
        )
    } else {
        (None, Some(stop_tx))
    };

    let monitor_arm = crate::autotune::research::monitor_probe::ArmCell::default();
    let armed = monitor_arm.clone();
    let mut monitor = PausableMonitor::start(
        move |event_tx, stop_rx| {
            let config =
                crate::autotune::research::monitor_probe::configured(&monitor_config, &armed);
            tokio::spawn(async move {
                crate::session::run_monitor(config, None, Some(event_tx), Some(stop_rx)).await
            })
        },
        stop_rx,
    );
    // The monitoring study's switch of the running campaign, kept while management work holds the coordinator.
    let mut monitor_switch = None;

    let controller_result: anyhow::Result<()> = async {
    loop {
        if let Some(coordinator) = research_coordinator.as_ref() {
            monitor_switch = coordinator.monitor_switch();
        }
        monitor_pause::follow(&mut monitor, monitor_switch.as_ref(), &monitor_arm, &mut runtime);
        #[cfg(feature = "wayland-probe")]
        if let Some(coordinator) = research_coordinator.as_mut() {
            research_idle.set_target(coordinator.desktop_idle_target());
            coordinator
                .set_desktop_idle(research_idle.observation(), research_idle.recheck());
        }
        let event = tokio::select! {
            _ = research_deadline_tick.tick(), if _research_server.is_some() && research_coordinator.is_some() => {
                let now = (crate::audit::unix_nanos_now() / 1_000_000_000)
                    .min(u128::from(u64::MAX)) as u64;
                let coordinator = research_coordinator.as_mut().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                if coordinator.finalization_due() {
                    let coordinator = research_coordinator.take().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                    research_work = Some(spawn_research_work(&mut runtime, coordinator, move |coordinator, now| {
                        coordinator.drive_finalization(now);
                    }));
                } else if coordinator.deadline_due(now) {
                    let coordinator = research_coordinator.take().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                    research_work = Some(spawn_research_work(&mut runtime, coordinator, move |coordinator, now| {
                        coordinator.on_deadline(now);
                    }));
                } else if coordinator.drive_due() {
                    let coordinator = research_coordinator.take().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                    research_work = Some(spawn_research_work(&mut runtime, coordinator, move |coordinator, now| {
                        coordinator.drive_attempts(now);
                    }));
                } else {
                    schedule_research_recovery(coordinator, &runtime, now, &recovery_tx);
                }
                continue;
            }
            event = monitor.next() => match event {
                Some(event) => event,
                None => break Ok(()),
            },
            Some((generation, context)) = host_context_rx.recv(), if research_coordinator.is_some() => {
                if !host_context_refresh.current(generation) {
                    continue; // queued by a refresh that has since stopped
                }
                let coordinator = research_coordinator.as_mut().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                coordinator.set_host_context(context);
                let now = (crate::audit::unix_nanos_now() / 1_000_000_000)
                    .min(u128::from(u64::MAX)) as u64;
                schedule_research_recovery(coordinator, &runtime, now, &recovery_tx);
                continue;
            }
            Some(result) = recovery_rx.recv(), if research_coordinator.is_some() => {
                let coordinator = research_coordinator.as_mut().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                coordinator.set_mutable_action_present(
                    runtime.has_active_experiment()
                        || runtime.has_kept_actions()
                        || runtime.controller_state().active_experiment.is_some(),
                );
                coordinator.set_controller_cooldown(runtime.cooldown_snapshot());
                coordinator.finish_recovery(result);
                if coordinator.host_refresh_complete() && host_context_refresh.active() {
                    host_context_refresh.stop();
                }
                coordinator.set_refresh_active(host_context_refresh.active());
                continue;
            }
            Some(request) = research_rx.recv(), if research_coordinator.is_some() => {
                let mut coordinator = research_coordinator.take().ok_or_else(|| anyhow::anyhow!("research coordinator unavailable"))?;
                coordinator.set_mutable_action_present(
                    runtime.has_active_experiment()
                        || runtime.has_kept_actions()
                        || runtime.controller_state().active_experiment.is_some(),
                );
                // Reserve before dispatch: admission and durable writes run off the monitor
                // loop, but no normal action can start while their result is unresolved.
                research_work = Some(spawn_research_work(&mut runtime, coordinator, move |coordinator, now| {
                    coordinator.handle(request, now);
                }));
                continue;
            }
            Some(result) = async {
                match research_work.as_mut() {
                    Some(work) => Some(work.await),
                    None => None,
                }
            }, if research_work.is_some() => {
                research_work = None;
                let coordinator = result.map_err(|error| anyhow::anyhow!("research management task failed: {error}"))?;
                // Admission freezes these facts. Future launch and block code must re-attest
                // its own context; repeatedly hashing the game here cannot supply that proof.
                let mut coordinator = coordinator;
                if coordinator.host_refresh_complete() {
                    if host_context_refresh.active() {
                        host_context_refresh.stop();
                    }
                } else {
                    host_context_refresh.start(|generation, sender| {
                        spawn_host_context_refresh(refresh_context.clone(), sender, generation)
                    });
                }
                coordinator.set_refresh_active(host_context_refresh.active());
                research_coordinator = Some(coordinator);
                continue;
            }
        };
        runtime.research_campaign_active = _research_server.is_some()
            && research_coordinator.as_ref().is_none_or(|coordinator| coordinator.owns_action_slot());
        install_research_observers(&mut runtime, research_coordinator.as_ref());
        if let Some(Ok(mut switch)) = monitor_switch.as_ref().map(|switch| switch.lock()) {
            if matches!(event, MonitorEvent::Interval { .. }) {
                switch.interval();
            }
            switch.saw(&event);
        }
        runtime.on_event(event)?;
        event_loop_iterations = event_loop_iterations.saturating_add(1);
        if event_loop_iterations.is_multiple_of(30)
            && let Some(handle) = worker_handle.as_mut()
            && !handle.is_alive()
        {
            handle.restart()?;
            if handle.restart_count()
                > runtime
                    .config()
                    .daemon_config
                    .autotune
                    .privileged_worker_restart_limit
            {
                anyhow::bail!("privileged_worker_crash_loop");
            }
        }
    }
    }.await;

    #[cfg(feature = "wayland-probe")]
    drop(research_idle);

    // Stopping the driver stops the game, so what was applied to it is given back first, while it can be read.
    runtime.release_research_actions();

    let management_result = if let Some(work) = research_work {
        work.await.map(Some).map_err(|error| {
            anyhow::anyhow!("research management task failed during shutdown: {error}")
        })
    } else {
        Ok(research_coordinator.take())
    };
    let cooldown = runtime.cooldown_snapshot();
    let management_result = match management_result {
        Ok(Some(mut coordinator)) => match tokio::task::spawn_blocking(move || {
            coordinator.set_controller_cooldown(cooldown);
            let now =
                (crate::audit::unix_nanos_now() / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
            coordinator.shutdown_driver(now)
        })
        .await
        {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!("research shutdown task failed: {error}")),
        },
        Ok(None) => Ok(()),
        Err(error) => Err(error),
    };
    drop(host_context_refresh);
    if let Some(stop_task) = stop_task {
        stop_task.abort();
        let _ = stop_task.await;
    }

    let controller_result = match (controller_result, management_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
        (Err(controller), Err(management)) => Err(anyhow::anyhow!(
            "controller loop failed: {controller:#}; research management failed: {management:#}"
        )),
    };
    let monitor_result = match controller_result {
        Err(error) => {
            let _ = monitor.finish(true).await;
            Err(error)
        }
        Ok(()) => monitor.finish(false).await,
    };
    let shutdown_poll = Duration::from_millis(
        runtime
            .config()
            .daemon_config
            .autotune
            .privileged_worker_shutdown_poll_ms,
    );
    settle_before_worker_shutdown(&mut runtime, monitor_result, |_| {
        if let Some(handle) = worker_handle.as_mut() {
            handle.shutdown_gracefully(Duration::from_millis(3_000), shutdown_poll)?;
        }
        Ok(())
    })
}

pub(super) fn settle_before_worker_shutdown(
    runtime: &mut AutotuneRuntime,
    monitor_result: anyhow::Result<String>,
    shutdown: impl FnOnce(&AutotuneRuntime) -> anyhow::Result<()>,
) -> anyhow::Result<AutotuneControllerExit> {
    let settlement = finish_autotune_controller_session(runtime, monitor_result);
    let shutdown = shutdown(runtime);
    match (settlement, shutdown) {
        (Ok(exit), Ok(())) => Ok(exit),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(settlement), Err(shutdown)) => Err(anyhow::anyhow!(
            "controller settlement failed: {settlement:#}; worker shutdown failed: {shutdown:#}"
        )),
    }
}

/// A funnel campaign's action child shares its gate and observers with the runtime; otherwise there are none. While
/// management work holds the coordinator on another thread, what was installed stays: that work may be waiting for the
/// runtime to give an action back before it stops the game.
fn install_research_observers(
    runtime: &mut AutotuneRuntime,
    coordinator: Option<&super::research_control::ResearchCoordinator>,
) {
    let Some(coordinator) = coordinator else {
        return;
    };
    runtime.set_research_action_gate(coordinator.action_gate());
    runtime.set_research_telemetry(coordinator.telemetry());
    runtime.set_research_resident(coordinator.resident());
    runtime.set_research_capture_root(coordinator.capture_root());
}

/// The host facts a research admission needs, collected every 30 seconds off the event loop.
fn spawn_host_context_refresh(
    context: super::AutotuneRuntimeConfig,
    sender: mpsc::Sender<super::session_host_refresh::Observation>,
    generation: u64,
) -> tokio::task::JoinHandle<()> {
    let validation_override_present = context.validation_override.is_some();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            let snapshot = context.clone();
            let result = match tokio::task::spawn_blocking(move || {
                super::super::research::host::collect_campaign_facts(
                    &snapshot,
                    validation_override_present,
                    false,
                )
            })
            .await
            {
                Ok(result) => result,
                Err(_) => continue,
            };
            if sender.send((generation, result)).await.is_err() {
                break;
            }
        }
    })
}

fn spawn_research_work(
    runtime: &mut AutotuneRuntime,
    mut coordinator: super::research_control::ResearchCoordinator,
    work: impl FnOnce(&mut super::research_control::ResearchCoordinator, u64) + Send + 'static,
) -> tokio::task::JoinHandle<super::research_control::ResearchCoordinator> {
    runtime.research_campaign_active = true;
    // Work handed off may finalize the campaign, which seals what the controller holds now.
    coordinator.set_controller_cooldown(runtime.cooldown_snapshot());
    tokio::task::spawn_blocking(move || {
        let now = (crate::audit::unix_nanos_now() / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
        work(&mut coordinator, now);
        coordinator
    })
}

pub(super) fn schedule_research_recovery(
    coordinator: &mut super::research_control::ResearchCoordinator,
    runtime: &AutotuneRuntime,
    now: u64,
    sender: &mpsc::Sender<anyhow::Result<super::research_recovery::RecoveredCampaign>>,
) {
    coordinator.set_mutable_action_present(
        runtime.has_active_experiment()
            || runtime.has_kept_actions()
            || runtime.controller_state().active_experiment.is_some(),
    );
    let Some(job) = coordinator.prepare_recovery(now) else {
        return;
    };
    let sender = sender.clone();
    tokio::spawn(async move {
        let result = match tokio::task::spawn_blocking(move || job.run()).await {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!("research recovery task failed: {error}")),
        };
        let _ = sender.send(result).await;
    });
}

fn finish_autotune_controller_session(
    runtime: &mut AutotuneRuntime,
    monitor_result: anyhow::Result<String>,
) -> anyhow::Result<AutotuneControllerExit> {
    let reason = match monitor_result {
        Ok(reason) => reason,
        Err(err) => {
            if let Err(rollback_err) =
                runtime.rollback_on_stop("autotune controller session failed before clean shutdown")
            {
                return Err(anyhow::anyhow!(
                    "monitor failed with {err:#}; additionally failed to rollback active experiment: {rollback_err:#}"
                ));
            }
            return Err(err);
        }
    };

    if let Some(snapshot) =
        runtime.rollback_on_stop(&format!("autotune controller session stopped: {reason}"))?
    {
        log::info!(
            "autotune_controller_session_exit_rollback_complete phase={:?} active_experiment={}",
            snapshot.phase,
            snapshot.active_experiment.is_some()
        );
    }

    Ok(AutotuneControllerExit {
        reason,
        last_decision: runtime.last_decision().cloned(),
    })
}

#[cfg(test)]
mod research_management_tests {
    use super::*;

    #[test]
    fn queued_management_uses_time_at_execution() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
            .unwrap();
        runtime.block_on(async {
            let (started_tx, started_rx) = oneshot::channel();
            let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let busy = tokio::task::spawn_blocking(move || {
                let _ = started_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            });
            started_rx.await.unwrap();
            let mut controller =
                AutotuneRuntime::new(AutotuneRuntimeConfig::observe(None, None, None));
            let coordinator = super::super::research_control::ResearchCoordinator::new(
                None,
                None,
                "BlockedHostIdentity",
            );
            let (sample_tx, sample_rx) = oneshot::channel();
            let work = spawn_research_work(&mut controller, coordinator, move |_, now| {
                let _ = sample_tx.send(now);
            });
            tokio::time::sleep(Duration::from_millis(1_100)).await;
            let release_time =
                (crate::audit::unix_nanos_now() / 1_000_000_000).min(u128::from(u64::MAX)) as u64;
            release_tx.send(()).unwrap();
            assert!(sample_rx.await.unwrap() >= release_time);
            busy.await.unwrap();
            work.await.unwrap();
        });
    }

    #[tokio::test(flavor = "current_thread")]
    async fn slow_management_keeps_the_slot_reserved_without_blocking_the_executor() {
        let mut runtime = AutotuneRuntime::new(AutotuneRuntimeConfig::observe(None, None, None));
        let coordinator = super::super::research_control::ResearchCoordinator::new(
            None,
            None,
            "BlockedHostIdentity",
        );
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let work = spawn_research_work(&mut runtime, coordinator, move |_, _| {
            let _ = started_tx.send(());
            let _ = release_rx.recv_timeout(Duration::from_secs(5));
        });
        tokio::time::timeout(Duration::from_secs(2), started_rx)
            .await
            .unwrap()
            .unwrap();
        assert!(runtime.research_campaign_active);
        tokio::time::timeout(
            Duration::from_secs(1),
            tokio::time::sleep(Duration::from_millis(10)),
        )
        .await
        .unwrap();
        assert!(!work.is_finished());
        release_tx.send(()).unwrap();
        let coordinator = work.await.unwrap();
        assert!(!coordinator.owns_action_slot());
    }
}
