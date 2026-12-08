use std::{collections::VecDeque, time::Duration};

use super::{kept_release::candidate_memory_path_for, *};

impl OnlineAutotuneController {
    pub fn new(daemon_policy: DaemonPolicy, window_seconds: u64) -> Self {
        Self {
            policy: ControllerPolicy::from_daemon_policy(&daemon_policy),
            state: ControllerRuntimeState::default(),
            window: RollingWindow::new(Duration::from_secs(window_seconds)),
            active_profile_state: ActiveProfileState::default(),
        }
    }
}

impl AutotuneRuntime {
    pub fn new(config: AutotuneRuntimeConfig) -> Self {
        let daemon_policy = config.daemon_policy.clone();
        let window_seconds = config.window_seconds;
        let mut controller = OnlineAutotuneController::new(daemon_policy, window_seconds);
        controller.state.validation_override = config.validation_override.clone();
        if let Some(path) = candidate_memory_path_for(&config) {
            controller.state.candidate_memory =
                crate::autotune::candidate_memory::CandidateMemory::load(&path);
        }

        let (kpi_collector, kpi_observation) = super::kpi_source::load(&config);
        Self {
            research_campaign_active: false,
            research_action_gate: None,
            research_telemetry: None,
            research_resident: None,
            research_capture_root: None,
            target_state: RuntimeTargetState::new(config.tree_pid()),
            kpi_collector,
            kpi_observation,
            controller,
            latest_focus: None,
            latest_drop_counters: DropCountersSnapshot::default(),
            previous_drop_counters: DropCountersSnapshot::default(),
            offender_sampler: std::sync::Mutex::default(),
            candidate_memory_saved: std::sync::Mutex::default(),
            frame_source: None,
            owner_cache: std::sync::Mutex::default(),
            managed_source: None,
            frame_epoch: 0,
            frame_clock: crate::telemetry::frame_clock::FrameClock::default(),
            interval_anchor: None,
            monitor_anchor: None,
            frame_generation: 0,
            clock_generation: 0,
            last_frame_discovery: None,
            sensor_hub: super::sensor_hub::SensorHub::new(std::path::Path::new("/proc")),
            context_cache: std::sync::Mutex::default(),
            claimed_domains: std::collections::BTreeSet::new(),
            recent_diagnoses: VecDeque::new(),
            activity_classifier: ActivityClassifier::new(5),
            live_experiments: LiveExperimentManager::new(),
            phase_machine: AutotuneRuntimePhaseMachine::default(),
            last_observation: AutotuneObservation::default(),
            last_decision: None,
            last_plan_result: None,
            last_dry_run_plan_files: Vec::new(),
            pending_history_context: None,
            lifecycle: Default::default(),
            config,
        }
    }
}
