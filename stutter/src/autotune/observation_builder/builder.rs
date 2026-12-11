use std::path::Path;

use super::*;
use crate::{
    autotune::{
        activity::ActivityLevel,
        observation::AutotuneObservation,
        quality::OnlineDataQualityPolicy,
        rolling_window::RollingWindow,
        state::SituationKind,
        system_context::{SystemContextSnapshotInput, collect_system_context},
    },
    diagnosis::LiveDiagnosisEntry,
    focus::FocusGroupKind,
    process_tree::TaskMap,
};

pub struct AutotuneObservationBuilder;

#[derive(Clone, Debug)]
pub struct AutotuneObservationFocus {
    pub kind: FocusGroupKind,
    pub root_pids: Vec<u32>,
    pub root_starttimes: std::collections::BTreeMap<u32, u64>,
    pub member_pids: Vec<u32>,
    pub confidence: f32,
    pub situation: SituationKind,
    pub reasons: Vec<String>,
}

pub struct AutotuneObservationBuilderInput<'a> {
    pub window: &'a RollingWindow,
    pub online_data_quality_policy: &'a OnlineDataQualityPolicy,
    pub focus: Option<&'a AutotuneObservationFocus>,
    pub root_pid: Option<u32>,
    pub active_target_count: usize,
    pub active_tasks: &'a TaskMap,
    pub recent_diagnoses: Vec<LiveDiagnosisEntry>,
    pub proc_root: &'a Path,
    pub sys_root: &'a Path,
    pub activity_level: ActivityLevel,
    /// Sustained background CPU consumers measured by the runtime; members of the target are
    /// removed here, where the target's process set is known.
    pub offenders: Vec<crate::autotune::offenders::OffenderProcess>,
    /// Tasks outside the target whose active configuration must still be read (the tasks an
    /// active experiment changed), so its live state stays verifiable.
    pub extra_config_tids: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct AutotuneObservationBuildOutput {
    pub observation: AutotuneObservation,
}

impl AutotuneObservationBuilder {
    pub fn build(input: AutotuneObservationBuilderInput<'_>) -> AutotuneObservationBuildOutput {
        let window_score = input
            .window
            .score_with_quality_policy(input.online_data_quality_policy);
        let window_drops = input.window.drop_total();
        let focus = input.focus;
        let focus_kind = focus.map(|focus| focus.kind);
        let mut focus_confidence = focus.map(|focus| focus.confidence).unwrap_or(0.0);
        let focus_roots = focus
            .map(|focus| focus.root_pids.clone())
            .unwrap_or_default();
        let mut focus_reasons = focus.map(|focus| focus.reasons.clone()).unwrap_or_default();
        let primary_situation = focus
            .map(|focus| focus.situation)
            .unwrap_or(SituationKind::Unknown);
        let health_thresholds = crate::daemon::health::SystemHealthThresholds {
            max_ebpf_dropped_events: input.online_data_quality_policy.max_drop_counter_total,
            ..crate::daemon::health::SystemHealthThresholds::default()
        };
        let health_monitor = crate::daemon::health::SystemHealthMonitor::new(
            crate::daemon::health::SystemHealthProbeRoot {
                proc_root: input.proc_root.to_path_buf(),
                sys_root: input.sys_root.to_path_buf(),
                disk_path: Path::new("/").to_path_buf(),
            },
            health_thresholds,
        );
        let mut health_inputs = health_monitor.probe_inputs();
        health_inputs.ebpf_dropped_events = window_drops;
        let system_health = health_monitor.evaluate(health_inputs);
        let active_tasks =
            active_task_snapshots_from_active_tasks(input.proc_root, input.active_tasks);
        let protected_tasks = protected_tasks_from_active_tasks(input.active_tasks);
        let mut config_tasks = active_tasks.clone();
        config_tasks.extend(input.extra_config_tids.iter().map(|tid| {
            crate::autotune::observation::ActiveTaskSnapshot {
                tid: (*tid).into(),
                process_pid: (*tid).into(),
                comm: String::new(),
                class: crate::process_tree::TaskClass::Unknown,
                process_starttime_ticks: None,
                task_starttime_ticks: None,
                cgroup_path: None,
            }
        }));
        let system_context = collect_system_context(SystemContextSnapshotInput {
            proc_root: input.proc_root,
            sys_root: input.sys_root,
            active_tasks: &config_tasks,
            health: system_health,
            sampled_at_unix_nanos: crate::audit::unix_nanos_now(),
        });
        let capabilities = system_context.capabilities.clone();
        let offenders = input.offenders;
        let topology_signature = system_context.inventory.inventory_hash.clone();
        let mut active_config_snapshot = system_context.active_config.clone();
        // Offenders are outside the target tree, so the collector never read their niceness.
        for offender in &offenders {
            active_config_snapshot
                .nice
                .per_tid
                .extend(offender.task_nice.iter().map(|(tid, nice)| (*tid, *nice)));
        }
        let target_root_pid = input.root_pid.or_else(|| focus_roots.first().copied());
        let mut workload_identity = workload_identity_from_runtime_context(
            input.proc_root,
            target_root_pid,
            focus_kind,
            input.active_tasks,
        );
        if let Some(focus) = focus.filter(|focus| !focus.root_starttimes.is_empty()) {
            let expected = target_root_pid
                .and_then(|pid| focus.root_starttimes.get(&pid))
                .copied();
            let observed = workload_identity
                .as_ref()
                .and_then(|identity| identity.process_starttime_ticks);
            if expected.is_none() || observed != expected {
                workload_identity = None;
                focus_confidence = 0.0;
                focus_reasons.push("focus_root_identity_changed_before_observation".to_owned());
            }
        }
        let runnable_members = runnable_target_processes(
            target_root_pid,
            input.root_pid.is_some(),
            focus,
            input.active_tasks,
        );
        let mut objective_signals = match target_root_pid {
            Some(root) => input.window.objective_signals_for_identified_target(
                root,
                workload_identity
                    .as_ref()
                    .and_then(|identity| identity.process_starttime_ticks),
                &super::tasks::runnable_target_identities(&runnable_members, input.active_tasks),
            ),
            None => input.window.objective_signals(),
        };
        objective_signals.runnable_target_starttime_ticks = workload_identity
            .as_ref()
            .and_then(|identity| identity.process_starttime_ticks);
        if objective_signals
            .compile_fixed_work
            .as_ref()
            .is_some_and(|work| {
                Some(work.start.target_starttime_ticks)
                    != objective_signals.runnable_target_starttime_ticks
            })
        {
            objective_signals.compile_fixed_work = None;
            objective_signals.signal_quality.compile_throughput =
                crate::autotune::objective::ObjectiveSignalQuality::Missing;
            objective_signals.compile_fixed_work_unavailable_reason = Some(
                "fixed-work target process identity no longer matches the selected target"
                    .to_owned(),
            );
        }
        apply_focus_gpu_resolution(
            &mut objective_signals,
            input.proc_root,
            target_root_pid,
            &active_tasks,
            &system_context.inventory,
        );

        let mut observation = AutotuneObservation {
            now_unix_nanos: system_context.sampled_at_unix_nanos,
            elapsed_ms: input.window.latest_elapsed_ms().unwrap_or(0),
            target_present: input.active_target_count > 0 || window_score.scored_samples > 0,
            target_root_pid,
            active_target_count: input.active_target_count,
            scored_task_count: window_score.scored_task_count,
            interval_count: window_score.interval_count,
            scored_samples: window_score.scored_samples,
            score: stutter_score_from_runtime_window_score(&window_score),
            data_quality: window_score.data_quality.clone(),
            activity_level: input.activity_level,
            objective_signals,
            primary_situation,
            situation: Default::default(),
            focus_kind,
            focus_confidence,
            focus_roots,
            focus_reasons,
            recent_diagnoses: input.recent_diagnoses,
            system_health: system_context.health.clone(),
            capabilities,
            topology_signature: Some(topology_signature),
            workload_identity,
            active_tasks,
            protected_tasks,
            background_offenders: offenders
                .into_iter()
                .filter(|offender| !runnable_members.contains(&offender.pid.as_u32()))
                .collect(),
            external_owners: None,
            sensor_readings: Vec::new(),
            active_config_snapshot: Some(active_config_snapshot),
            system_context: Some(system_context),
            frame_count: window_score.frame_count,
            frame_p99_ms: window_score.frame_p99_ms,
            frame_max_ms: window_score.frame_max_ms,
            drop_counter_total: window_drops,
        };
        observation.refresh_situation_classification();

        AutotuneObservationBuildOutput { observation }
    }
}
