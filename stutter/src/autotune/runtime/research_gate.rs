//! The runtime side of the research action gate: while a research campaign owns the action slot
//! the normal controller still plans, but a candidate proceeds only when the gate permits it (an
//! authorized game action on the frozen game process, one at a time), and after every event the
//! gate is told what the experiment manager shows so it can settle only with a proven restoration.

use std::sync::{Arc, Mutex};

use stutter_core::ids::{ExperimentId, Pid};

use super::AutotuneRuntime;
use crate::autotune::{
    planning::candidate::CandidateAction,
    research::{
        ResearchAction,
        action_gate::{ActionGate, Holding, process_identity},
    },
};

pub(crate) type SharedGate = Arc<Mutex<ActionGate>>;

#[cfg(test)]
thread_local! {
    /// Stands in for the wall clock a permit is stamped with, for a test whose attempts sit at synthetic times.
    pub(crate) static PERMIT_AT: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

fn research_action_of(candidate: &CandidateAction) -> Option<ResearchAction> {
    match candidate {
        CandidateAction::CpuAffinityProfile { .. } => Some(ResearchAction::CpuAffinityProfile),
        CandidateAction::CgroupPlacement { .. } => Some(ResearchAction::CgroupPlacement),
        _ => None,
    }
}

impl AutotuneRuntime {
    /// Install (or remove) the gate an action child arms. Without one, research suppression is the
    /// blanket one it always was.
    pub fn set_research_action_gate(&mut self, gate: Option<SharedGate>) {
        self.research_action_gate = gate;
    }

    /// Whether the research gate permits this candidate now. Any candidate that is not an
    /// authorized game action on an identifiable process is refused.
    pub(super) fn research_gate_permits(&mut self, candidate: &CandidateAction) -> bool {
        let Some(gate) = self.research_action_gate.as_ref() else {
            return false;
        };
        let Some(target) = candidate.target_root_pid().and_then(process_identity) else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        #[cfg(test)]
        let now = PERMIT_AT.get().unwrap_or(now);
        gate.lock()
            .map(|mut gate| gate.permit(research_action_of(candidate), target, now))
            .unwrap_or(false)
    }

    /// Install (or remove) the observer the funnel reads each attempt's telemetry receipt from.
    pub fn set_research_telemetry(
        &mut self,
        telemetry: Option<crate::autotune::research::telemetry_observer::SharedTelemetry>,
    ) {
        self.research_telemetry = telemetry;
    }

    /// Install (or remove) the observer the funnel reads each attempt's observed window from.
    pub fn set_research_resident(
        &mut self,
        resident: Option<crate::autotune::research::resident_observer::SharedResident>,
    ) {
        self.research_resident = resident;
    }

    /// Install (or remove) the running campaign's study-owned capture root. While it is set, frames are discovered there in
    /// place of the configured root; a change of root retires the current source, so frames found under one root never
    /// pass as the other's.
    pub fn set_research_capture_root(&mut self, root: Option<std::path::PathBuf>) {
        if root == self.research_capture_root {
            return;
        }
        self.research_capture_root = root;
        self.retire_frame_source();
        // The new root is looked at on the next tick, not after the old root's discovery interval.
        self.last_frame_discovery = None;
    }

    /// Report an interval event the runtime just handled: the records it carried and the events its sources
    /// dropped. Reading only; the observer counts what concerns the attested game process.
    pub(super) fn observe_research_intervals(
        &self,
        records: &[crate::metrics::IntervalRecord],
        lost_events: u64,
    ) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_intervals(records, lost_events);
        }
    }

    /// Read the CPU's throttle counters for the controller's window and the observer's.
    pub(super) fn observe_cpu_throttle(&mut self, elapsed_ms: u64) {
        let root = std::path::Path::new(crate::autotune::cpu_throttle::CPU_ROOT);
        // A failed read is pushed too: a window must not reach across it.
        let counters = self.cpu_counters.read(root, elapsed_ms);
        let accept = self
            .config
            .daemon_config
            .autotune
            .research_accept_no_power_limit_notice;
        let window = &mut self.controller.window;
        window.accept_no_power_limit_notice(accept);
        window.push_cpu_throttle(elapsed_ms, counters.thermal);
        window.push_cpu_power_limit(elapsed_ms, counters.power_limit);
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_cpu_throttle(elapsed_ms, counters, accept);
        }
    }

    /// Report the planning decision the runtime just emitted (the planner's own account of what it offered).
    pub(super) fn observe_research_decision(&self, entry: &super::AutotuneDecisionStreamEntry) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_decision(entry.target_root_pid, entry.planner.as_ref());
        }
    }

    /// Count an apply the root worker refused before writing: the error carries the worker's own reason code.
    pub(super) fn observe_research_apply_error(&self, error: &anyhow::Error) {
        let text = format!("{error:#}");
        let refused = crate::daemon::privilege::RESEARCH_PREWRITE_REFUSALS
            .iter()
            .any(|code| text.contains(&format!("{code}: ")));
        if refused
            && let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_worker_refusal();
        }
    }

    /// Report a live diagnosis the runtime just received.
    pub(super) fn observe_research_diagnosis(&self, entry: &crate::diagnosis::LiveDiagnosisEntry) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_diagnosis(&entry.attributed, diagnosis_basis(entry));
        }
    }

    /// Report a GPU sample event the runtime just handled, with the origin its measured collection range states on the monitor
    /// clock (Audit 32 section 5), or none when the sampler measured none.
    pub(super) fn observe_research_gpu_sample(
        &self,
        sample: &crate::recorder::GpuSample,
        acquisition: Option<&crate::metrics::source_clock::AcquisitionRange>,
    ) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            match super::frame_source::gpu_origin(
                self.monitor_anchor.as_ref(),
                acquisition,
                sample.elapsed_ms,
                self.clock_generation,
            ) {
                Some(origin) => observer.observe_sourced_gpu(sample, origin),
                None => observer.observe_gpu(sample),
            }
        }
    }

    /// Report a monitor frame event the runtime just handled (held for the foreground frame-tail guard). While a managed source
    /// runs, its frames reach the observer with their measured origin instead; these carry none, and one attempt must not mix
    /// the two.
    pub(super) fn observe_research_frame(&self, frame: &crate::recorder::FrameEvent) {
        if self.managed_source.is_none()
            && let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_frame(frame);
        }
    }

    /// Report a block I/O event the runtime just handled (held for the I/O diagnosis case).
    pub(super) fn observe_research_io(&self, event: &crate::recorder::BlockIoRecord) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_block_io(event);
        }
    }

    /// Report a CPU frequency event the runtime just handled (held for the power guard).
    pub(super) fn observe_research_cpu_freq(&self, event: &crate::recorder::CpuFreqRecord) {
        if let Some(resident) = self.research_resident.as_ref()
            && let Ok(mut observer) = resident.lock()
        {
            observer.observe_cpu_freq(event);
        }
    }

    /// Report what the runtime just saw: a frame event, and the frame source's own status. Reading
    /// only; nothing here changes what the controller does.
    pub(super) fn observe_research_telemetry(&mut self, frame_event: bool) {
        let Some(telemetry) = self.research_telemetry.as_ref() else {
            return;
        };
        let snapshot = self.frame_source.as_ref().and_then(|source| {
            source.lock().ok().map(|status| {
                crate::autotune::research::telemetry_observer::SourceSnapshot::of(
                    &status,
                    std::time::Instant::now(),
                )
            })
        });
        if let Ok(mut observer) = telemetry.lock() {
            // While a managed source supplies the frames they are counted where they are read; a bus frame states no
            // producer and is not the attempt's.
            if frame_event && self.managed_source.is_none() {
                observer.count_frame();
            }
            match snapshot {
                Some(snapshot) => observer.observe_source(snapshot),
                // A status that could not be read is not a source that went away.
                None if self.frame_source.is_none() => observer.observe_source_absent(),
                None => {}
            }
        }
    }

    /// Tell the gate how an experiment ended, as the controller itself reports it. Other events say nothing.
    pub(super) fn note_research_outcome(
        &self,
        outcome: &crate::autotune::live_experiment::LiveExperimentOutcome,
        reason: &str,
    ) {
        use crate::autotune::live_experiment::LiveExperimentEvent;
        let (Some(gate), Some(context)) = (&self.research_action_gate, &outcome.history_context)
        else {
            return;
        };
        if matches!(
            outcome.event,
            LiveExperimentEvent::Kept
                | LiveExperimentEvent::Reverted
                | LiveExperimentEvent::Faulted
        ) && let Ok(mut gate) = gate.lock()
        {
            // The comparison the decision rested on: the controller's own baseline and candidate signals.
            let evidence = serde_json::to_value(&context.objective_evidence).unwrap_or_default();
            gate.note_ended(
                &context.experiment_id,
                (outcome.event.as_str(), reason, evidence),
            );
        }
    }

    /// Give back whatever is applied under the gate and let the gate read the game before it is stopped.
    pub(super) fn release_research_actions(&mut self) {
        let held = self
            .research_action_gate
            .as_ref()
            .is_some_and(crate::autotune::research::action_gate::holds_stop);
        if held {
            self.observe_research_gate();
        }
    }

    /// Tell the gate what the experiment manager shows after an event.
    pub(super) fn observe_research_gate(&mut self) {
        let Some(gate) = self.research_action_gate.as_ref() else {
            return;
        };
        // The campaign may ask for kept actions to be restored while the attempt that applied them still runs, and for
        // everything back before it stops the game.
        let (stop, release) = gate.lock().map_or((false, false), |mut gate| {
            (gate.take_stop_request(), gate.take_release_request())
        });
        if stop {
            if let Err(error) = self.rollback_on_stop("research attempt stopping") {
                log::warn!("research stop could not restore an action: {error:#}");
            }
        } else if release && let Err(error) = self.release_kept_actions("research settlement") {
            log::warn!("research settlement could not release a kept action: {error:#}");
        }
        let Some(gate) = self.research_action_gate.as_ref() else {
            return;
        };
        let active = self.live_experiments.has_active_experiment();
        let kept = self.controller.active_profile_state.kept_action_count();
        // Every action the manager holds, attributed by experiment, action and process.
        let held = |id: &ExperimentId, candidate: &CandidateAction| Holding {
            experiment_id: id.clone(),
            action: research_action_of(candidate),
            pid: candidate.target_root_pid().map(Pid::new),
            measurement: None,
        };
        let holdings: Vec<Holding> = self
            .live_experiments
            .current_experiment()
            .map(|current| {
                let seconds =
                    |nanos: u128| u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
                Holding {
                    measurement: Some((
                        seconds(current.washout_until_unix_nanos),
                        seconds(current.measure_until_unix_nanos),
                    )),
                    ..held(&current.experiment_id, &current.candidate)
                }
            })
            .into_iter()
            .chain(
                self.controller
                    .active_profile_state
                    .kept_actions()
                    .map(|(_, kept)| held(&kept.experiment_id, &kept.candidate)),
            )
            .collect();
        if let Ok(mut gate) = gate.lock() {
            gate.observe_holdings(active, kept, holdings);
        }
    }
}

/// A bounded account of what a live diagnosis was anchored on and why: it is kept with every event.
fn diagnosis_basis(entry: &crate::diagnosis::LiveDiagnosisEntry) -> Vec<String> {
    const LINES: usize = 4;
    const CHARS: usize = 160;
    let anchor = format!("anchor {:?} {}", entry.anchor_class, entry.anchor_comm);
    std::iter::once(anchor)
        .chain(entry.evidence.iter().take(LINES).cloned())
        .map(|line| line.chars().take(CHARS).collect())
        .collect()
}
