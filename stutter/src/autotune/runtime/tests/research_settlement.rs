//! The campaign's settlement request through the production runtime: a real CPU affinity change on a process this test
//! owns, kept by the normal comparison, released by the normal rollback and proven against `/proc`. Nothing here touches
//! a game, the GPU or any other process.

use std::sync::{Arc, Mutex};

use super::*;
use crate::{
    affinity::CpuMask,
    autotune::{
        kept_ledger::{kept_ledger_path, read_kept_ledger},
        objective::{ObjectiveKind, runnable_signal::complete_runnable_population_for_tests},
        research::{
            ResearchAction,
            action_child::ActionChildScope,
            action_gate::{ActionGate, process_identity, procfs_state_with_known_processes},
        },
    },
    profiles::{Profile, ProfileRule},
};

/// The stand-in target and everything the runtime holds about it. The process is killed only when the round is over,
/// after every readback.
struct Round {
    child: std::process::Child,
    dir: std::path::PathBuf,
    original: String,
    runtime: AutotuneRuntime,
    gate: Arc<Mutex<ActionGate>>,
}

impl Drop for Round {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn allowed(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .unwrap()
        .trim()
        .to_owned()
}

pub(super) fn observation(round_pid: u32, now_seconds: u128, p99_ns: u64) -> AutotuneObservation {
    let mut observation = high_quality_game_observation_with_focus_confidence(0.95);
    observation.now_unix_nanos = now_seconds * 1_000_000_000;
    observation.target_root_pid = Some(round_pid);
    let mut signals = ObjectiveSignals::default();
    complete_runnable_population_for_tests(&mut signals);
    signals.runnable_target_root_pid = Some(round_pid);
    signals.runnable_target_starttime_ticks =
        process_identity(round_pid).map(|target| target.start_ticks);
    signals.runnable_latency_p99_ns = Some(p99_ns);
    signals.runnable_latency_p99_floor_ns = Some(p99_ns);
    signals.runnable_over_5ms = Some(0);
    observation.objective_signals = signals;
    let task = crate::autotune::observation::ActiveTaskSnapshot {
        tid: round_pid.into(),
        process_pid: round_pid.into(),
        comm: "sleep".to_owned(),
        class: crate::process_tree::TaskClass::Game,
        process_starttime_ticks: process_identity(round_pid).map(|target| target.start_ticks),
        task_starttime_ticks: process_identity(round_pid).map(|target| target.start_ticks),
        cgroup_path: std::fs::read_to_string(format!("/proc/{round_pid}/cgroup"))
            .ok()
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.strip_prefix("0::").map(str::to_owned))
            }),
    };
    observation.active_tasks = vec![task];
    observation.active_config_snapshot =
        Some(crate::autotune::active_config::collect_active_config(
            crate::autotune::active_config::ActiveConfigCollectorInput {
                proc_root: std::path::Path::new("/proc"),
                sys_root: std::path::Path::new("/sys"),
                active_tasks: &observation.active_tasks,
                capabilities: &crate::daemon::capabilities::DaemonCapabilities::default(),
                inventory: &crate::system_inventory::SystemInventory::probe(),
            },
        ));
    observation
}

impl Round {
    /// The normal controller applies the affinity change the gate permitted. `None` when the runtime's bounded `/proc`
    /// scan did not reach the stand-in, in which case nothing was changed and another round is safe.
    fn applied(name: &str) -> Option<Self> {
        let child = std::process::Command::new("sleep")
            .arg("120")
            .spawn()
            .unwrap();
        let pid = child.id();
        let standin = Profile {
            name: "stand-in".to_owned(),
            rules: vec![ProfileRule {
                affinity: Some(CpuMask::parse("0").unwrap()),
                nice: None,
                ionice: None,
                match_class: Vec::new(),
                match_comm: vec![
                    crate::process_tree::CompiledPattern::new("sleep".to_owned()).unwrap(),
                ],
            }],
        };
        let candidate = CandidateAction::cpu_affinity_profile_for(
            standin,
            pid,
            ObjectiveKind::GameRunnableLatency,
        );
        let dir = temp_runtime_plan_dir(name);
        let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(pid), None)
            .with_simulated_candidates(vec![candidate.clone()]);
        config.history_log = None;
        config.controller_journal_path = Some(dir.join("controller-journal.json"));
        let mut runtime = AutotuneRuntime::new(config);
        runtime.research_campaign_active = true;
        let until = crate::audit::unix_nanos_now() / 1_000_000_000 + 600;
        let gate = Arc::new(Mutex::new(
            ActionGate::new(
                ActionChildScope::new(
                    [ResearchAction::CpuAffinityProfile],
                    process_identity(pid).expect("the stand-in is alive"),
                    u64::try_from(until).unwrap(),
                ),
                Box::new(|| Some(0)),
            )
            .with_state_probe(Box::new(procfs_state_with_known_processes)),
        ));
        runtime.set_research_action_gate(Some(gate.clone()));
        let mut round = Self {
            original: allowed(pid),
            child,
            dir,
            runtime,
            gate,
        };
        assert!(round.runtime.research_gate_permits(&candidate));
        let before = observation(pid, 1, 4_000_000);
        // As the tick does before it acts: a restore reads back the tasks of the latest observation.
        round.runtime.last_observation = before.clone();
        let decision = decide_autotune_transition(
            &round.runtime.controller.policy,
            &round.runtime.controller.state,
            &before,
            Some(candidate),
        );
        if let Err(error) =
            round
                .runtime
                .apply_decision_side_effects(&before, &decision, "real apply")
        {
            assert!(
                super::nothing_was_changed(&error),
                "apply failed: {error:#}"
            );
            return None;
        }
        assert_eq!(allowed(pid), "0", "the runtime really changed the affinity");
        round.runtime.observe_research_gate();
        Some(round)
    }

    fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The normal comparison at the end of the window, with the tail halved, so the candidate is kept.
    fn keep(&mut self) {
        let experiment_id = self
            .runtime
            .live_experiments
            .current_experiment()
            .expect("an experiment is running")
            .experiment_id
            .clone();
        let after = observation(self.pid(), 100, 2_000_000);
        // As the tick does before it acts: a later release reads back the tasks of the latest observation.
        self.runtime.last_observation = after.clone();
        self.runtime
            .apply_decision_side_effects(
                &after,
                &AutotuneDecision::KeepCurrent {
                    experiment_id,
                    reason: "candidate improved".to_owned(),
                },
                "candidate improved",
            )
            .unwrap();
        self.runtime.observe_research_gate();
        assert!(self.runtime.has_kept_actions(), "the comparison kept it");
        assert_eq!(allowed(self.pid()), "0", "a kept action stays applied");
    }

    /// The campaign asks, and the runtime's next look at the gate acts on it.
    fn request_settlement(&mut self) {
        self.gate.lock().unwrap().request_release();
        self.runtime.observe_research_gate();
    }

    fn assert_settled_and_restored(&self) {
        assert_eq!(allowed(self.pid()), self.original, "restored in the kernel");
        assert!(!self.runtime.has_kept_actions());
        let gate = self.gate.lock().unwrap();
        assert!(!gate.is_busy());
        assert_eq!(gate.outstanding_tokens(), Some(0));
        let evidence = gate.evidence();
        assert!(
            evidence.clean && evidence.kernel_state_proven,
            "{evidence:?}"
        );
        assert_eq!(evidence.settled.len(), 1, "{evidence:?}");
        assert_eq!(evidence.receipts.len(), 1, "{evidence:?}");
    }

    /// The receipt carries the controller's own end with the comparison the runtime really made, and that comparison
    /// replays: what a qualified action study requires of it.
    fn assert_controller_ended(&self, ended: &str) {
        let receipts = self.gate.lock().unwrap().evidence().receipts_json();
        assert_eq!(receipts[0]["controller_ended"], ended, "{receipts}");
        let recorded: crate::autotune::objective::ObjectiveEvidence =
            serde_json::from_value(receipts[0]["controller_evidence"].clone()).unwrap();
        assert!(recorded.replays(), "{receipts}");
        assert_eq!(recorded.improved(), ended == "kept", "{receipts}");
    }

    fn ledger_entries(&self) -> usize {
        read_kept_ledger(&kept_ledger_path(&self.dir.join("controller-journal.json")))
            .map(|ledger| ledger.entries.len())
            .unwrap_or(0)
    }
}

/// Run `scenario` on a fresh applied round, retrying rounds the bounded scan truncated (nothing was changed on those)
/// until a deadline: a loaded host can truncate many in a row.
fn on_applied_round(name: &str, scenario: impl FnOnce(Round)) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let round = loop {
        if let Some(round) = Round::applied(name) {
            break round;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the scan budget truncated every round"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    };
    scenario(round);
}

#[test]
fn a_settlement_request_releases_a_kept_action_and_the_gate_proves_the_restoration() {
    on_applied_round("settle-kept", |mut round| {
        round.keep();
        assert_eq!(round.ledger_entries(), 1);
        assert!(round.gate.lock().unwrap().is_busy(), "kept is outstanding");
        round.request_settlement();
        round.assert_settled_and_restored();
        round.assert_controller_ended("kept");
        assert_eq!(round.ledger_entries(), 0);
        let journal = crate::autotune::controller_journal::read_controller_journal(
            &round.dir.join("controller-journal.json"),
        )
        .unwrap();
        assert_eq!(
            journal.state(),
            crate::autotune::controller_journal::ControllerJournalState::Clean
        );
        // Asking again changes nothing and adds no second record.
        round.request_settlement();
        round.assert_settled_and_restored();
    });
}

/// A request that arrives while the comparison is still open releases nothing and is not remembered: the campaign
/// repeats it, and the request after the keep releases.
#[test]
fn a_request_during_an_open_comparison_leaves_it_running_until_asked_again() {
    on_applied_round("settle-early", |mut round| {
        round.request_settlement();
        assert!(round.runtime.has_active_experiment());
        assert_eq!(allowed(round.pid()), "0");
        round.keep();
        assert!(round.runtime.has_kept_actions());
        round.request_settlement();
        round.assert_settled_and_restored();
    });
}

#[test]
fn a_restore_that_fails_stays_outstanding_until_a_later_request_restores_it() {
    on_applied_round("settle-failed-restore", |mut round| {
        round.keep();
        let restore = round
            .runtime
            .controller
            .active_profile_state
            .kept_actions()
            .next()
            .and_then(|(_, kept)| kept.rollback.restore_path().cloned())
            .expect("an affinity keep has a restore file");
        let held_back = restore.with_extension("held-back");
        fs::rename(&restore, &held_back).unwrap();
        round.request_settlement();
        assert_eq!(allowed(round.pid()), "0", "nothing was restored");
        assert!(round.runtime.has_kept_actions());
        assert_eq!(round.ledger_entries(), 1);
        {
            let gate = round.gate.lock().unwrap();
            assert!(gate.is_busy());
            let evidence = gate.evidence();
            assert!(!evidence.clean, "{evidence:?}");
            assert!(evidence.settled.is_empty(), "{evidence:?}");
        }
        fs::rename(&held_back, &restore).unwrap();
        round.request_settlement();
        round.assert_settled_and_restored();
    });
}

/// A cancel or a health halt reaches the runtime as a stop, which releases what was kept without being asked.
#[test]
fn a_stop_releases_a_kept_action_and_a_late_request_finds_nothing() {
    on_applied_round("settle-stop", |mut round| {
        round.keep();
        round.runtime.rollback_on_stop("research cancel").unwrap();
        round.runtime.observe_research_gate();
        round.assert_settled_and_restored();
        round.request_settlement();
        round.assert_settled_and_restored();
    });
}

#[test]
fn a_reverted_comparison_is_settled_without_a_request() {
    on_applied_round("settle-reverted", |mut round| {
        let experiment_id = round
            .runtime
            .live_experiments
            .current_experiment()
            .expect("an experiment is running")
            .experiment_id
            .clone();
        round
            .runtime
            .apply_decision_side_effects(
                &observation(round.pid(), 100, 8_000_000),
                &AutotuneDecision::Revert {
                    experiment_id,
                    reason: "candidate regressed".to_owned(),
                },
                "candidate regressed",
            )
            .unwrap();
        round.runtime.observe_research_gate();
        round.assert_settled_and_restored();
        round.assert_controller_ended("reverted");
        round.request_settlement();
        round.assert_settled_and_restored();
    });
}

/// Before the game is stopped everything applied to it is given back, an open comparison included, and nothing further
/// may be applied to that game.
#[test]
fn a_stop_request_reverts_an_open_comparison_and_refuses_another_apply() {
    on_applied_round("stop-open", |mut round| {
        assert!(round.runtime.has_active_experiment());
        assert!(
            round.gate.lock().unwrap().request_stop(),
            "the open comparison holds the stop"
        );
        round.runtime.observe_research_gate();
        round.assert_settled_and_restored();
        assert!(!round.runtime.has_active_experiment());
        assert!(
            !round.gate.lock().unwrap().request_stop(),
            "nothing is held"
        );
        let target = process_identity(round.pid()).expect("still alive");
        let now = u64::try_from(crate::audit::unix_nanos_now() / 1_000_000_000).unwrap();
        assert!(!round.gate.lock().unwrap().permit(
            Some(ResearchAction::CpuAffinityProfile),
            target,
            now
        ));
    });
}

/// The shutdown path releases on its own, without waiting for the runtime's next event.
#[test]
fn a_shutdown_gives_back_a_kept_action_before_the_driver_stops_the_game() {
    on_applied_round("stop-shutdown", |mut round| {
        round.keep();
        round.runtime.release_research_actions();
        round.assert_settled_and_restored();
        assert!(!round.gate.lock().unwrap().request_stop());
    });
}

/// Through the entry point the session loop calls: an ordinary event is enough for the runtime to act on the campaign's
/// settlement request, and a live diagnosis reaches the research observer's window.
#[test]
fn the_runtimes_event_path_settles_a_request_and_records_a_diagnosis() {
    use crate::autotune::research::resident_observer::{SharedResident, guard_events};
    on_applied_round("settle-on-event", |mut round| {
        round.keep();
        let resident: SharedResident = Default::default();
        let target = process_identity(round.pid()).unwrap();
        resident.lock().unwrap().arm(target, Some(0), 1_000);
        round.runtime.set_research_resident(Some(resident.clone()));
        round.gate.lock().unwrap().request_release();
        round
            .runtime
            .on_event(crate::session_events::MonitorEvent::LiveDiagnosis {
                entry: Box::new(crate::diagnosis::LiveDiagnosisEntry {
                    elapsed_ms: 1,
                    cause: crate::diagnosis::StutterCause::GameThreadSchedulerDelay,
                    confidence: crate::diagnosis::Confidence::Low,
                    anchor_class: crate::process_tree::TaskClass::Game,
                    anchor_comm: "sleep".into(),
                    evidence: Vec::new(),
                    attributed: vec![crate::diagnosis::StutterCause::GameThreadSchedulerDelay],
                }),
            })
            .unwrap();
        round.assert_settled_and_restored();
        let windows = resident.lock().unwrap().freeze(1_010);
        let events = guard_events::record(&windows);
        assert_eq!(events[0]["events"][0]["kind"], "diagnosis", "{events}");
    });
}

/// The journal the runtime really writes, and the gate's real receipt, pass the check an action study is qualified by:
/// the states it writes only move forward and join the receipt, for a keep that was released and for a revert.
#[test]
fn the_runtimes_own_journal_satisfies_the_provenance_check() {
    use crate::autotune::{
        controller_journal::{ControllerJournalRecord, set_journal_tap},
        research::{child_verify::AttemptProcess, controller_provenance, evidence_archive},
    };
    let _turn = evidence_archive::TAP_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for kept in [true, false] {
        let written: Arc<Mutex<Vec<ControllerJournalRecord>>> = Default::default();
        let seen = written.clone();
        set_journal_tap(Some(Arc::new(move |record| {
            seen.lock().unwrap().push(record.clone());
        })));
        on_applied_round("settle-journal", |mut round| {
            let target = process_identity(round.pid()).unwrap();
            if kept {
                round.keep();
                round.request_settlement();
            } else {
                let experiment_id = round
                    .runtime
                    .live_experiments
                    .current_experiment()
                    .unwrap()
                    .experiment_id
                    .clone();
                round
                    .runtime
                    .apply_decision_side_effects(
                        &observation(round.pid(), 100, 8_000_000),
                        &AutotuneDecision::Revert {
                            experiment_id,
                            reason: "candidate regressed".to_owned(),
                        },
                        "candidate regressed",
                    )
                    .unwrap();
                round.runtime.observe_research_gate();
            }
            round.assert_settled_and_restored();
            let receipts = round.gate.lock().unwrap().evidence().receipts_json();
            let transaction = receipts[0]["transaction"].as_str().unwrap().to_owned();
            let own: Vec<ControllerJournalRecord> = written
                .lock()
                .unwrap()
                .iter()
                // Tests running beside this one share synthetic experiment names; the process identity is this round's.
                .filter(|record| {
                    record
                        .experiment_id
                        .as_ref()
                        .is_some_and(|id| id.as_str() == transaction)
                        && record.target_identity.as_ref().is_some_and(|identity| {
                            identity.starts_with(&format!(
                                "pid:{}:starttime:{}",
                                target.pid.as_u32(),
                                target.start_ticks
                            ))
                        })
                })
                .cloned()
                .collect();
            let process = AttemptProcess {
                slot: 0,
                pid: target.pid,
                start_ticks: target.start_ticks,
                uid: target.uid,
                started_unix: 0,
                completed_unix: u64::MAX / 2_000_000_000,
            };
            let states: Vec<_> = own.iter().map(|record| record.state).collect();
            assert_eq!(
                controller_provenance::verify(
                    &serde_json::to_vec(&own).unwrap(),
                    ResearchAction::CpuAffinityProfile,
                    &receipts,
                    &[process],
                ),
                Ok(()),
                "kept={kept} states={states:?} {receipts}"
            );
        });
        set_journal_tap(None);
    }
}

/// One gated experiment by the production runtime on the stand-in `pid`, for a study whose attempts sit at the synthetic
/// second `at`: the gate permits, the normal decision applies the real affinity change, the comparison regresses and the
/// normal revert restores it. `None` when the gate refused; `Some(None)` when it permitted and the bounded `/proc` scan
/// missed the stand-in (nothing was changed); otherwise the experiment's name.
pub(crate) fn gated_revert_at(
    gate: &Arc<Mutex<ActionGate>>,
    pid: u32,
    journal: &std::path::Path,
    at: u64,
    tokens: &std::sync::atomic::AtomicU32,
) -> Option<Option<String>> {
    let standin = Profile {
        name: "stand-in".to_owned(),
        rules: vec![ProfileRule {
            affinity: Some(CpuMask::parse("0").unwrap()),
            nice: None,
            ionice: None,
            match_class: Vec::new(),
            match_comm: vec![
                crate::process_tree::CompiledPattern::new("sleep".to_owned()).unwrap(),
            ],
        }],
    };
    let candidate =
        CandidateAction::cpu_affinity_profile_for(standin, pid, ObjectiveKind::GameRunnableLatency);
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(pid), None)
        .with_simulated_candidates(vec![candidate.clone()]);
    config.history_log = None;
    config.controller_journal_path = Some(journal.to_path_buf());
    let mut runtime = AutotuneRuntime::new(config);
    runtime.research_campaign_active = true;
    runtime.set_research_action_gate(Some(gate.clone()));
    crate::autotune::runtime::research_gate::PERMIT_AT.set(Some(at));
    let permitted = runtime.research_gate_permits(&candidate);
    crate::autotune::runtime::research_gate::PERMIT_AT.set(None);
    if !permitted {
        return None;
    }
    crate::autotune::controller_journal::STAMP_SECONDS.set(Some(at));
    let before = observation(pid, u128::from(at), 4_000_000);
    let decision = decide_autotune_transition(
        &runtime.controller.policy,
        &runtime.controller.state,
        &before,
        Some(candidate),
    );
    if let Err(error) = runtime.apply_decision_side_effects(&before, &decision, "composed apply") {
        assert!(
            super::nothing_was_changed(&error),
            "apply failed: {error:#}"
        );
        runtime.observe_research_gate();
        crate::autotune::controller_journal::STAMP_SECONDS.set(None);
        return Some(None);
    }
    // The stand-in runtime mutates directly: the token the worker would hold is the test's to show.
    tokens.store(1, std::sync::atomic::Ordering::SeqCst);
    runtime.observe_research_gate();
    let experiment_id = runtime
        .live_experiments
        .current_experiment()
        .expect("the permitted candidate became an experiment")
        .experiment_id
        .clone();
    tokens.store(0, std::sync::atomic::Ordering::SeqCst);
    runtime
        .apply_decision_side_effects(
            &observation(pid, u128::from(at) + 1, 8_000_000),
            &AutotuneDecision::Revert {
                experiment_id: experiment_id.clone(),
                reason: "candidate regressed".to_owned(),
            },
            "candidate regressed",
        )
        .unwrap();
    crate::autotune::controller_journal::STAMP_SECONDS.set(None);
    runtime.observe_research_gate();
    Some(Some(experiment_id.as_str().to_owned()))
}
