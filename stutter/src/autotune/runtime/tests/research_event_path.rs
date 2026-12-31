//! The controller path from the monitor's events alone, on a process this test owns: no decision or apply is called
//! directly.

use std::sync::{Arc, Mutex};

use super::*;
use crate::{
    affinity::CpuMask,
    autotune::{
        objective::ObjectiveKind,
        research::{
            ResearchAction,
            action_child::ActionChildScope,
            action_gate::{ActionGate, process_identity, procfs_state_with_known_processes},
        },
    },
    profiles::{Profile, ProfileRule},
};

fn allowed(pid: u32) -> String {
    fs::read_to_string(format!("/proc/{pid}/status"))
        .unwrap()
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .unwrap()
        .trim()
        .to_owned()
}

/// What the monitor sends for one second of a game whose runnable delay is `delay_ns`: its live diagnosis and its
/// interval.
fn game_second(
    runtime: &mut AutotuneRuntime,
    pid: u32,
    second: u64,
    delay_ns: u64,
) -> anyhow::Result<()> {
    use crate::{
        ebpf_loader::DropCountersSnapshot, metrics::LatencyHistogram, process_tree::TaskClass,
        recorder::IntervalRecord, session_events::MonitorEvent,
    };
    let cause = crate::diagnosis::StutterCause::GameThreadSchedulerDelay;
    runtime.on_event(MonitorEvent::LiveDiagnosis {
        entry: Box::new(crate::diagnosis::LiveDiagnosisEntry {
            elapsed_ms: second * 1_000,
            cause,
            confidence: crate::diagnosis::Confidence::High,
            anchor_class: TaskClass::Game,
            anchor_comm: "sleep".into(),
            evidence: Vec::new(),
            attributed: vec![cause],
        }),
    })?;
    let mut histogram = LatencyHistogram::new();
    for _ in 0..2_000 {
        histogram.record(delay_ns);
    }
    // The tail counters the monitor keeps beside its histogram: the signal refuses a population where they disagree.
    let tail = |threshold: u64| if delay_ns > threshold { 2_000 } else { 0 };
    runtime.on_event(MonitorEvent::Interval {
        elapsed_ms: second * 1_000,
        records: vec![IntervalRecord {
            psi_read: true,
            elapsed_ms: second * 1_000,
            process_pid: Some(pid),
            // As the monitor records it: the runnable signal counts only this very process.
            process_start_ticks: process_identity(pid).map(|process| process.start_ticks),
            class: TaskClass::Game,
            samples: 2_000,
            max_ns: delay_ns,
            histogram: histogram.snapshot(),
            over_1ms: tail(1_000_000),
            over_2ms: tail(2_000_000),
            over_5ms: tail(5_000_000),
            ..Default::default()
        }],
        drop_counters: DropCountersSnapshot::default(),
    })?;
    Ok(())
}

/// The whole controller path from the monitor's events alone: focus and telemetry through `on_event` make the planner
/// propose, the research gate permit, the runtime apply a real affinity change, and, once the window has passed with a
/// worse tail, decide and restore it. Nothing calls a decision or an apply directly.
#[test]
fn monitor_events_alone_drive_a_gated_action_to_a_proven_restoration() {
    use crate::{
        autotune::state::SituationKind, focus::FocusGroupKind, session_events::MonitorEvent,
    };
    let round = |_| -> Option<()> {
        let mut child = std::process::Command::new("sleep")
            .arg("120")
            .spawn()
            .unwrap();
        let pid = child.id();
        let original = allowed(pid);
        let candidate = game_candidate(pid);
        let dir = temp_runtime_plan_dir("event-driven");
        let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(pid), None)
            .with_simulated_candidates(vec![candidate]);
        config.history_log = None;
        config.controller_journal_path = Some(dir.join("controller-journal.json"));
        config.candidate_window_seconds = 1;
        config.washout.washout_seconds = 0;
        let mut runtime = AutotuneRuntime::new(config);
        runtime.research_campaign_active = true;
        let until = u64::try_from(crate::audit::unix_nanos_now() / 1_000_000_000).unwrap() + 600;
        let gate = Arc::new(Mutex::new(
            ActionGate::new(
                ActionChildScope::new(
                    [ResearchAction::CpuAffinityProfile],
                    process_identity(pid).unwrap(),
                    until,
                ),
                Box::new(|| Some(0)),
            )
            .with_state_probe(Box::new(procfs_state_with_known_processes)),
        ));
        runtime.set_research_action_gate(Some(gate.clone()));
        runtime
            .on_event(MonitorEvent::FocusChanged {
                elapsed_ms: 0,
                old_kind: None,
                new_kind: FocusGroupKind::Game,
                root_starttimes: Default::default(),
                root_pids: vec![pid],
                member_pids: vec![pid],
                confidence: 0.95,
                score: 1.0,
                situation: SituationKind::GameCpuSchedulerPressure,
                reasons: Vec::new(),
            })
            .unwrap();
        // The monitor's snapshot of the game's tasks: what the runtime verifies the live state against.
        let start_ticks = process_identity(pid).unwrap().start_ticks;
        let task = crate::process_tree::TaskInfo {
            tid: pid.into(),
            process_pid: pid.into(),
            process_ppid: std::process::id().into(),
            comm: "sleep".to_owned(),
            process_comm: "sleep".to_owned(),
            process_starttime_ticks: Some(start_ticks),
            task_starttime_ticks: Some(start_ticks),
            exe_dev: None,
            exe_ino: None,
            class: crate::process_tree::TaskClass::Game,
            sched_policy: Some(0),
            from_cgroup: false,
        };
        runtime
            .on_event(MonitorEvent::TargetSnapshot {
                elapsed_ms: 0,
                active_targets: [(task.tid, task)].into_iter().collect(),
                removed_targets: Vec::new(),
            })
            .unwrap();
        let mut second = 1;
        while !runtime.has_active_experiment() && second <= 30 {
            if game_second(&mut runtime, pid, second, 4_000_000).is_err() {
                break;
            }
            second += 1;
        }
        let applied = runtime.has_active_experiment() && allowed(pid) == "0";
        if applied {
            std::thread::sleep(std::time::Duration::from_millis(1_200));
            while runtime.has_active_experiment() && second <= 90 {
                if game_second(&mut runtime, pid, second, 12_000_000).is_err() {
                    break;
                }
                second += 1;
            }
        }
        let outcome = applied.then(|| {
            let after = allowed(pid);
            let evidence = gate.lock().unwrap().evidence();
            (after, evidence, runtime.has_active_experiment())
        });
        let _ = runtime.rollback_on_stop("test end");
        let _ = child.kill();
        let _ = child.wait();
        let _ = fs::remove_dir_all(&dir);
        // The bounded /proc scan can miss the stand-in, and then nothing is applied: another round.
        let (after, evidence, still_active) = outcome?;
        assert!(!still_active, "the window ended in a decision");
        assert_eq!(after, original, "restored by the runtime's own decision");
        assert!(
            evidence.clean && evidence.kernel_state_proven,
            "{evidence:?}"
        );
        assert_eq!(evidence.settled.len(), 1, "{evidence:?}");
        let receipts = evidence.receipts_json();
        assert_eq!(receipts[0]["controller_ended"], "reverted", "{receipts}");
        let recorded: crate::autotune::objective::ObjectiveEvidence =
            serde_json::from_value(receipts[0]["controller_evidence"].clone()).unwrap();
        assert!(recorded.replays() && !recorded.improved(), "{receipts}");
        Some(())
    };
    (0..20)
        .find_map(round)
        .expect("the scan budget truncated every round");
}

/// As `gated_revert_at`, with nothing decided or applied by the caller: the monitor's events alone make the runtime
/// propose, the study's gate permit, the runtime apply and, after its window passes with a worse tail, restore. The
/// permit and journal stamps are pinned to the study's attempt time `at`. `None`: nothing was permitted or applied
/// (the bounded process scan can miss the stand-in).
pub(crate) fn event_revert_at(
    gate: &Arc<Mutex<ActionGate>>,
    pid: u32,
    journal: &std::path::Path,
    at: u64,
    tokens: &std::sync::atomic::AtomicU32,
) -> Option<Option<String>> {
    use std::sync::atomic::Ordering;

    use crate::{
        autotune::state::SituationKind, focus::FocusGroupKind, session_events::MonitorEvent,
    };
    let mut config = AutotuneRuntimeConfig::apply_low_risk(None, Some(pid), None)
        .with_simulated_candidates(vec![game_candidate(pid)]);
    config.history_log = None;
    config.controller_journal_path = Some(journal.to_path_buf());
    config.candidate_window_seconds = 1;
    config.washout.washout_seconds = 0;
    let mut runtime = AutotuneRuntime::new(config);
    runtime.research_campaign_active = true;
    runtime.set_research_action_gate(Some(gate.clone()));
    crate::autotune::runtime::research_gate::PERMIT_AT.set(Some(at));
    crate::autotune::controller_journal::STAMP_SECONDS.set(Some(at));
    let start_ticks = process_identity(pid)?.start_ticks;
    let task = crate::process_tree::TaskInfo {
        tid: pid.into(),
        process_pid: pid.into(),
        process_ppid: std::process::id().into(),
        comm: "sleep".to_owned(),
        process_comm: "sleep".to_owned(),
        process_starttime_ticks: Some(start_ticks),
        task_starttime_ticks: Some(start_ticks),
        exe_dev: None,
        exe_ino: None,
        class: crate::process_tree::TaskClass::Game,
        sched_policy: Some(0),
        from_cgroup: false,
    };
    runtime
        .on_event(MonitorEvent::FocusChanged {
            elapsed_ms: 0,
            old_kind: None,
            new_kind: FocusGroupKind::Game,
            root_starttimes: Default::default(),
            root_pids: vec![pid],
            member_pids: vec![pid],
            confidence: 0.95,
            score: 1.0,
            situation: SituationKind::GameCpuSchedulerPressure,
            reasons: Vec::new(),
        })
        .unwrap();
    runtime
        .on_event(MonitorEvent::TargetSnapshot {
            elapsed_ms: 0,
            active_targets: [(task.tid, task)].into_iter().collect(),
            removed_targets: Vec::new(),
        })
        .unwrap();
    let mut second = 1;
    while !runtime.has_active_experiment() && second <= 30 {
        if game_second(&mut runtime, pid, second, 4_000_000).is_err() {
            break;
        }
        second += 1;
    }
    let experiment = runtime
        .live_experiments
        .current_experiment()
        .map(|current| current.experiment_id.as_str().to_owned());
    if experiment.is_some() {
        // The stand-in runtime mutates directly: the token the worker would hold is the test's to show.
        tokens.store(1, Ordering::SeqCst);
        runtime.observe_research_gate();
        tokens.store(0, Ordering::SeqCst);
        std::thread::sleep(std::time::Duration::from_millis(1_200));
        while runtime.has_active_experiment() && second <= 90 {
            if game_second(&mut runtime, pid, second, 12_000_000).is_err() {
                break;
            }
            second += 1;
        }
        assert!(
            !runtime.has_active_experiment(),
            "the window ended in a decision"
        );
        runtime.observe_research_gate();
    }
    let _ = runtime.rollback_on_stop("test end");
    crate::autotune::runtime::research_gate::PERMIT_AT.set(None);
    crate::autotune::controller_journal::STAMP_SECONDS.set(None);
    // As `gated_revert_at`: no experiment on a treated attempt means nothing was changed and the round is missed, to
    // be run again, never silently counted as an attempt that needed nothing. A runtime that never acts fails every
    // round.
    Some(experiment)
}

/// Only a profile named for the game is a candidate in a game situation.
fn game_candidate(pid: u32) -> CandidateAction {
    CandidateAction::cpu_affinity_profile_for(
        Profile {
            name: "game-stand-in".to_owned(),
            rules: vec![ProfileRule {
                affinity: Some(CpuMask::parse("0").unwrap()),
                nice: None,
                ionice: None,
                match_class: Vec::new(),
                match_comm: vec![
                    crate::process_tree::CompiledPattern::new("sleep".to_owned()).unwrap(),
                ],
            }],
        },
        pid,
        ObjectiveKind::GameRunnableLatency,
    )
}
