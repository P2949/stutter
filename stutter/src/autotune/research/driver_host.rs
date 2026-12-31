//! What the driver asks of whatever launches, watches and stops one attempt.

use super::{
    super::{
        action_gate::SharedActionGate,
        dispatch_context::{ArmSpec, DispatchContextV1},
        journal::AttemptSlot,
    },
    Progress,
};

/// Whether the desktop is still idle now: a launch gate asks it again, after the slow checks, because input can resume
/// while the captured reading is still young (A50-01).
pub type IdleRecheck = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

pub trait AttemptHost {
    fn observe_idle_recheck(&mut self, _recheck: Option<IdleRecheck>) {}
    /// Latest independently observed idle timestamp, or None when occupied or unknown.
    fn observe_desktop_idle(&mut self, _idle_at: Option<std::time::Instant>) {}
    /// When no user input has occurred recently (idle inhibitors aside); only this may interrupt a running attempt.
    fn observe_user_input_idle(&mut self, _input_idle_at: Option<std::time::Instant>) {}
    /// The session's compositor was lost: an attempt in flight ends the campaign (PLAN P7 stop conditions).
    fn observe_compositor_lost(&mut self, _lost: bool) {}
    /// The digest of the desktop's display as it is now; `None` when it cannot be read.
    fn display_sha256(&mut self) -> Option<String> {
        None
    }
    /// A durable health stop (a GPU reset) is on record: no further attempt may ever launch.
    fn health_blocked(&mut self) -> bool {
        false
    }
    /// Owned CPU pressure (a pressure session, a diagnosis load, outside compilation) is withheld by the platform-health
    /// disposition (A47-01). A production host answers from real machine-check evidence and fails closed; a fixture host
    /// that has no platform says false.
    fn cpu_pressure_withheld(&mut self) -> bool {
        false
    }
    /// The Proton factors enabled for the attempts that follow (a feature study's one factor, else empty); the
    /// host derives each arm's environment from this, never from the slot alone.
    fn set_enabled_factors(&mut self, _factors: &[super::super::ResearchFactor]) {}
    /// The managed frame capture the running study's frozen intent declares (Audit 37 section 3); `None`: uninstrumented.
    fn set_instrumentation(
        &mut self,
        _contract: Option<crate::autotune::research::managed_capture::InstrumentationContractV1>,
    ) {
    }
    /// The temperature band the running study's frozen confirmation rule holds its attempts to (`None`: no band to hold).
    /// A host that can read its sensors starts no attempt until the machine is inside it and steady.
    fn set_thermal_band(&mut self, _band: Option<crate::autotune::research::thermal::ThermalBand>) {
    }
    /// The code of a thermal wait that spent its whole bounded budget without settling: no attempt can start in this
    /// study, and it is not charged one. `None` while the wait is still within its budget or there is no band.
    fn thermal_terminal(&self) -> Option<&'static str> {
        None
    }
    /// The thermal context of the running attempt, read at this moment, for a host whose attempt ends without a
    /// native result (a long session). `None` once taken, and where the host reads no sensors.
    fn take_thermal(&mut self) -> Option<crate::autotune::research::thermal::ThermalContext> {
        None
    }
    /// The treatment of every attempt of the running study, in schedule order (`None` for a study
    /// whose attempts are the Proton arms). A factor is applied only to attempts treated `On`.
    fn set_treatments(&mut self, _treatments: Option<Vec<super::super::Treatment>>) {}
    /// The index of the attempt currently launched.
    fn attempt_index(&mut self) -> Option<u32> {
        None
    }
    /// The treatment of the attempt currently launched, when the running study has treatments.
    fn attempt_treatment(&mut self) -> Option<super::super::Treatment> {
        None
    }
    /// Whether the arms' prefixes are comparable (all cold, or all warm and stamped by their own build). Observation only.
    fn check_prefixes(
        &mut self,
        _arms: &[super::super::ProtonSource],
    ) -> Result<Option<super::super::prefix_identity::PrefixClass>, &'static str> {
        Ok(None)
    }
    /// Whether the arms' own caches held anything, for the record beside the study (`arm_cache_state`).
    fn arm_caches(&mut self, _arms: &[super::super::ProtonSource]) -> &'static str {
        "unknown"
    }
    /// The sighted game process of the current attempt, once attested; an action child arms its gate on it.
    fn game_process(&mut self) -> Option<super::super::action_child::ChildTarget> {
        None
    }
    /// Whether the scene the running work unit froze, if it froze one, is confirmed now: loaded, not lost or drifted, and
    /// still witnessed. No action is applied and no measurement window opens before it is, and neither continues after.
    fn scene_admits(&mut self) -> bool {
        true
    }
    /// What the running game has mapped, bound to the arm's installation, when it can be read.
    fn runtime_witness(&mut self) -> Option<super::super::loaded_runtime::RuntimeWitness> {
        None
    }
    /// True only in a qualified automatic safe window.
    fn safe_window(&mut self) -> bool;
    fn arm_spec(&mut self, slot: &AttemptSlot) -> anyhow::Result<ArmSpec>;
    /// Start the game through Steam after the attempt is durable and armed.
    fn launch(&mut self, slot: &AttemptSlot, context: &DispatchContextV1) -> anyhow::Result<()>;
    fn poll(&mut self) -> Progress;
    fn abort(&mut self) -> anyhow::Result<()>;
    /// The gate whose held actions must be restored before this host stops a game.
    fn set_stop_hold(&mut self, _gate: SharedActionGate) {}
    /// One bounded step of the same stop: `Settled` when nothing owned remains, `Pending` while the settlement window
    /// is still open (the driver ticks again), `Unsettled` once it is not. The default is the blocking `abort`, for
    /// hosts with nothing to wait for.
    /// SHA-256 of a file of the tool this attempt runs, by path relative to the tool directory (`None` when the host
    /// has no tool directory or the file cannot be read).
    fn tool_file_sha256(&mut self, _relative: &str) -> Option<String> {
        None
    }
    fn abort_step(&mut self) -> super::super::steam_host::StopStep {
        if self.abort().is_ok() {
            super::super::steam_host::StopStep::Settled
        } else {
            super::super::steam_host::StopStep::Unsettled
        }
    }
}
