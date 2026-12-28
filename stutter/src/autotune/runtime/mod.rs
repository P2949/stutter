#[cfg(test)]
use std::time::Duration;
#[cfg(test)]
use std::{collections::BTreeMap, path::PathBuf};

pub(crate) mod acceptance;
pub(crate) mod config;
mod context_signature;
pub(crate) mod daemon_state;
pub(crate) mod decision_view;
pub(crate) mod emission;
mod frame_source;
mod guards;
pub(crate) mod history;
mod kept_release;
mod kpi_source;
mod lifecycle;
mod monitor_pause;
mod phase;
mod plan_output;
pub(crate) mod planning;
mod research_control;
pub(crate) mod research_gate;
mod research_recovery;
mod restore;
mod rollback_targets;
mod sensor_hub;
pub(crate) mod session;
mod session_host_refresh;
mod start;
mod state_snapshot;
mod stop;
pub(crate) mod stream;
pub(crate) mod target_state;
mod tick;
pub(crate) mod worker;

pub use config::{AutotuneRuntimeConfig, daemon_config_for_runtime_mode};
pub(crate) use config::{RESEARCH_PATHS_RULE, research_paths_valid, validate_runtime_config};
pub(crate) use context_signature::UNKNOWN_TOPOLOGY;
pub use daemon_state::daemon_phase_from_controller_phase;
pub(crate) use decision_view::data_quality_label;
pub(crate) use phase::AutotuneRuntimePhase;
pub use session::{AutotuneControllerExit, run_autotune_controller_session};
pub(crate) use stream::emit_decision_stream_entry;
pub use stream::{AutotuneDecisionStreamEntry, AutotuneDryRunPlanFileSummary};
pub use target_state::RuntimeTargetState;

#[cfg(test)]
use self::planning::top_denied_reason_for_plan;
use self::{history::RuntimeHistoryContext, phase::AutotuneRuntimePhaseMachine};
#[cfg(test)]
use crate::autotune::{
    controller::decide_autotune_transition,
    decision::{AutotuneDecision, ExperimentId},
    planning::candidate::CandidateAction,
    state::{ControllerPhase, SituationKind},
};
use crate::{
    autotune::{
        activity::ActivityClassifier,
        controller::{ControllerPolicy, ControllerRuntimeState},
        kept::ActiveProfileState,
        live_experiment::LiveExperimentManager,
        observation::AutotuneObservation,
        observation_builder::AutotuneObservationFocus,
        planner::PlanResult,
        rolling_window::RollingWindow,
    },
    daemon::DaemonPolicy,
    ebpf_loader::DropCountersSnapshot,
};
#[cfg(test)]
use crate::{daemon::policy::DaemonMode, session_events::MonitorEvent};

pub const DEFAULT_RUNTIME_WINDOW_SECONDS: u64 = 30;
pub const DEFAULT_RECENT_DIAGNOSIS_LIMIT: usize = 16;

const DAEMON_EMERGENCY_RESTORE_COMMAND: &str = "stutter daemon emergency-restore";

#[derive(Clone, Debug)]
pub struct OnlineAutotuneController {
    pub policy: ControllerPolicy,
    pub state: ControllerRuntimeState,
    pub window: RollingWindow,
    pub active_profile_state: ActiveProfileState,
}

#[derive(Debug)]
pub struct AutotuneRuntime {
    config: AutotuneRuntimeConfig,
    /// A resident research campaign owns the action slot until its action study grants it.
    research_campaign_active: bool,
    /// The per-candidate gate an action child arms; absent, research suppression is blanket.
    research_action_gate: Option<research_gate::SharedGate>,
    /// What the resident controller sees of the game during research attempts (absent: nothing kept).
    research_telemetry: Option<crate::autotune::research::telemetry_observer::SharedTelemetry>,
    research_resident: Option<crate::autotune::research::resident_observer::SharedResident>,
    /// The running campaign's study-owned capture root, read for frames in place of `frame_capture_root` while it is set.
    research_capture_root: Option<std::path::PathBuf>,
    cpu_counters: super::cpu_throttle::CounterTracker,
    controller: OnlineAutotuneController,
    latest_focus: Option<AutotuneObservationFocus>,
    target_state: RuntimeTargetState,
    latest_drop_counters: DropCountersSnapshot,
    /// The last cumulative BPF snapshot, to turn the next one into a per-interval loss.
    previous_drop_counters: DropCountersSnapshot,
    activity_classifier: ActivityClassifier,
    live_experiments: LiveExperimentManager,
    phase_machine: AutotuneRuntimePhaseMachine,
    last_observation: AutotuneObservation,
    last_decision: Option<AutotuneDecisionStreamEntry>,
    last_plan_result: Option<PlanResult>,
    last_dry_run_plan_files: Vec<AutotuneDryRunPlanFileSummary>,
    pending_history_context: Option<RuntimeHistoryContext>,
    lifecycle: lifecycle::RuntimeLifecycle,
    /// Reads sustained background CPU consumers while a game is the focused workload.
    offender_sampler: std::sync::Mutex<crate::autotune::offenders::OffenderSampler>,
    /// The bytes of the candidate memory last written, so an unchanged memory is not rewritten.
    candidate_memory_saved: std::sync::Mutex<Option<Vec<u8>>>,
    /// The independently collected frame source, when one was attached.
    frame_source: Option<crate::telemetry::live_source::SharedFrameSource>,
    kpi_collector: Option<crate::autotune::objective::source::KpiCollector>,
    kpi_observation: Option<crate::autotune::objective::source::KpiObservation>,
    /// The last owner probe and when it ran; `/proc` is not rescanned on every tick.
    /// The frame source found for the focused launch, when `frame_capture_root` is configured.
    managed_source: Option<crate::telemetry::managed_source::ManagedFrameSource>,
    frame_epoch: u64,
    /// Managed frames read while their placement was not yet bounded, not yet reported as lost to the research record.
    frame_withheld: u64,
    /// Maps the game's frame clock onto the monitor clock the rolling window is keyed on.
    frame_clock: crate::telemetry::frame_clock::FrameClock,
    /// The newest interval's monitor-clock time and when it arrived: the controller's "now".
    interval_anchor: Option<(u64, std::time::Instant)>,
    /// The monitor clock the intervals were stamped in (boot and monotonic origin bracket), from their own scheduler timing:
    /// a frame is mapped onto this clock, so its origin is stated only while the monitor states which clock that is.
    monitor_anchor: Option<crate::metrics::source_clock::MonitorClockAnchor>,
    /// Bumped whenever the frame mapping stops being the one earlier frames were placed under (new source, epoch, revised or
    /// newly known alignment, another monitor clock): frames of different generations never pass as one steady source.
    frame_generation: u64,
    /// Bumped only when the monitor clock itself changes or the monitor restarts: the GPU samples' generation.
    clock_generation: u64,
    last_frame_discovery: Option<std::time::Instant>,
    /// Always-on cheap sensors, sampled once per evaluation.
    sensor_hub: sensor_hub::SensorHub,
    /// The cached context signature: when computed, for which inventory and cgroup, and its value.
    context_cache: std::sync::Mutex<Option<(std::time::Instant, String, String)>>,
    /// The domains another owner claimed at the last owner probe.
    claimed_domains: std::collections::BTreeSet<crate::integrations::ResourceDomain>,
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::event_revert_at;
#[cfg(test)]
pub(crate) use tests::gated_revert_at;
