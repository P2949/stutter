//! The child-study funnel presented as a campaign driver. The resident controller drives one thing
//! per campaign and advances its lease from that thing's `Step`; this adapter lets the funnel be
//! that thing without changing any lease logic. Each tick polls the stage runner once and returns
//! the inner journalled driver's step (so the lease walks `Launching -> Sealing -> Analysing ->
//! NextArm -> AwaitSafeWindow` per attempt exactly as for a flat campaign), a campaign-level
//! termination (`Expired`, `ActiveBudgetExhausted`, `Cancelled`, `Halted`) when one occurs, and
//! `Done` only when every planned study has a recorded decision.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use super::{
    ResearchIntentV1,
    action_gate::SharedActionGate,
    arm_selection::{pilot_fps, pilot_of, screen_fps, screen_of, select_pair, viable_sources},
    child_ledger::{Disposition, open_for_campaign},
    child_runner::{RunnerStep, StageRunner},
    child_study::{ChildStudy, Stage, StudyArms},
    driver::{AttemptHost, Step},
    driver_attempts::{DriverStudyAttempts, SelectArms, StudyInputs},
    pilot_rule::FrozenConfirmationRule,
    study_executor::{HostStudyExecutor, ProfileHook},
    telemetry_observer::SharedTelemetry,
};

/// The rules qualified pilots froze, by pilot study digest: written from the ledger by the funnel,
/// read when a confirmation's inputs are chosen.
pub type RuleRegistry = Arc<Mutex<BTreeMap<String, FrozenConfirmationRule>>>;

/// The arms and rule of one child study, from its screen's measured FPS and the pilot's rule. A
/// screen runs across every authorized tool; every other stage across the control and the best
/// candidate; a confirmation also needs the rule its pilot froze.
pub fn inputs_for_study(
    parent: &ResearchIntentV1,
    study: &ChildStudy,
    fps: &BTreeMap<super::ProtonSource, Vec<f64>>,
    rule: Option<FrozenConfirmationRule>,
) -> anyhow::Result<StudyInputs> {
    if !matches!(study.stage, Stage::Init | Stage::Screen | Stage::Pilot) {
        anyhow::ensure!(
            super::pilot_rule::complete_rotations(fps.values().map(Vec::len)),
            "selection requires a full rotation of whole-run pilot measurements per viable build"
        );
    }
    Ok(match study.arms() {
        StudyArms::Listed => StudyInputs {
            arms: parent.prefix_init_arms.clone(),
            rule: None,
        },
        StudyArms::All => StudyInputs {
            arms: parent.tools.iter().map(|tool| tool.source).collect(),
            rule: None,
        },
        StudyArms::Viable => {
            let arms = viable_sources(parent, fps);
            if arms.len() < 2 {
                return Err(NoEligibleSource.into());
            }
            StudyInputs { arms, rule: None }
        }
        // A treatment study measures one build with the switch off and on: the stable control for an
        // action, and for a feature the best measured build that has an environment control for it.
        StudyArms::Single => StudyInputs {
            arms: vec![
                super::arm_selection::select_treatment_source(parent, study, fps)
                    .ok_or(NoEligibleSource)?,
            ],
            // The pilot's thresholds, not its thermal band: this study runs on its own schedule.
            rule: rule.map(|rule| rule.with_thermal_band(None)),
        },
        StudyArms::Pair => match study.stage {
            Stage::MatchedCachyOs => {
                let ca = parent
                    .tools
                    .iter()
                    .any(|tool| tool.source == super::ProtonSource::CachyOs);
                let c3 = parent
                    .tools
                    .iter()
                    .any(|tool| tool.source == super::ProtonSource::CachyOsV3);
                let ca_runs = fps.get(&super::ProtonSource::CachyOs);
                let c3_runs = fps.get(&super::ProtonSource::CachyOsV3);
                match (ca, c3, ca_runs, c3_runs) {
                    (true, true, Some(ca_runs), Some(c3_runs)) => {
                        let mut runs = Vec::new();
                        for &v in ca_runs {
                            runs.push((super::ProtonSource::CachyOs, v));
                        }
                        for &v in c3_runs {
                            runs.push((super::ProtonSource::CachyOsV3, v));
                        }
                        let matched_rule = super::pilot_rule::matched_rule(&runs, rule.as_ref())
                            .map_err(|e| anyhow::anyhow!("{e}"))?;
                        StudyInputs {
                            arms: vec![
                                super::ProtonSource::CachyOs,
                                super::ProtonSource::CachyOsV3,
                            ],
                            rule: Some(matched_rule),
                        }
                    }
                    _ => return Err(NoEligibleSource.into()),
                }
            }
            _ => StudyInputs {
                arms: select_pair(parent, fps).ok_or(NoEligibleSource)?.to_vec(),
                rule: match study.stage {
                    Stage::Confirm | Stage::Holdout => {
                        Some(rule.ok_or_else(|| anyhow::anyhow!("the pilot froze no rule"))?)
                    }
                    _ => None,
                },
            },
        },
    })
}

/// No measured viable pair or treatment source can run this study.
#[derive(Debug)]
pub struct NoEligibleSource;

impl std::fmt::Display for NoEligibleSource {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("no measured eligible source or comparison pair")
    }
}

impl std::error::Error for NoEligibleSource {}

/// Decide before a study starts whether its pair or treatment source can be selected at all, so a
/// study without viable inputs is blocked rather than halting the funnel or running on the wrong build.
/// A blocker that decides a study from the screen's results.
pub type SelectionBlocker = Box<dyn Fn(&ChildStudy) -> Option<&'static str> + Send>;

pub fn selection_blocker(
    campaign: std::fs::File,
    parent: ResearchIntentV1,
    rules: RuleRegistry,
) -> SelectionBlocker {
    let select = Mutex::new(production_inputs(campaign, parent, rules));
    Box::new(move |study| {
        if matches!(study.stage, Stage::Init | Stage::Screen) {
            return None;
        }
        let Ok(mut select) = select.lock() else {
            return Some("BlockedScreenUnavailable");
        };
        match select(study) {
            Ok(_) => None,
            Err(error) if error.downcast_ref::<NoEligibleSource>().is_some() => {
                Some("BlockedNoEligibleSource")
            }
            Err(error) => {
                let msg = error.to_string();
                if msg.contains("rebuild")
                    || msg.contains("tampered")
                    || msg.contains("PilotInvalid")
                    || msg.contains("evidence")
                    || msg.contains("corrupt")
                    || msg.contains("digest")
                {
                    Some("BlockedPredecessorCorrupt")
                } else if msg.contains("PilotTooThin") {
                    Some("BlockedPilotTooThin")
                } else {
                    Some("BlockedScreenUnavailable")
                }
            }
        }
    })
}

/// The production selector over a campaign's sealed screen evidence and the rule registry.
pub fn production_inputs(
    campaign: std::fs::File,
    parent: ResearchIntentV1,
    rules: RuleRegistry,
) -> SelectArms {
    Box::new(move |study| {
        let fps = match study.stage {
            Stage::Init | Stage::Screen => BTreeMap::new(),
            Stage::Pilot => screen_fps(&campaign, parent.uid, &screen_of(&parent, study)?)?,
            _ => pilot_fps(&campaign, parent.uid, &pilot_of(&parent, study)?)?,
        };
        // A treatment study does not depend on its pilot directly but is judged by its pilot's thresholds.
        let rule = study
            .depends_on
            .iter()
            .find_map(|digest| rules.lock().ok()?.get(digest).cloned())
            .or_else(|| {
                let pilot = pilot_of(&parent, study).ok()?;
                rules.lock().ok()?.get(&pilot.study_sha256).cloned()
            });
        inputs_for_study(&parent, study, &fps, rule)
    })
}

pub struct FunnelDriver {
    runner: StageRunner,
    executor: HostStudyExecutor<Box<dyn ProfileHook + Send>, DriverStudyAttempts>,
    /// The actions the campaign authorized.
    actions: Vec<super::ResearchAction>,
    /// Studies this build cannot run are decided with their blocker, never run or dropped.
    blocker: fn(&ChildStudy) -> Option<&'static str>,
    /// Blockers that depend on the screen's own results (no viable pair or treatment source).
    selection: Option<SelectionBlocker>,
    cancelled: bool,
    rules: RuleRegistry,
    /// The action gate an action child arms, shared with the runtime (absent: no action child).
    gate: Option<SharedActionGate>,
    /// What the resident runtime sees of the game, shared with it (absent: none kept).
    telemetry: Option<SharedTelemetry>,
    monitor: Option<super::monitor_switch::SharedMonitorSwitch>,
    /// The resident runtime's observed windows of each attempt, shared with it (absent: none kept).
    resident: Option<super::resident_observer::SharedResident>,
    /// The study-owned root the declared managed capture writes under, which the resident runtime reads frames from
    /// (absent: the intent declares no instrumentation).
    capture_root: Option<std::path::PathBuf>,
    /// The dedicated obligation slots a version 2 plan reserved, run once after the scientific studies are decided.
    slots: DedicatedSlots,
}

struct DedicatedSlots {
    campaign: std::fs::File,
    intent: ResearchIntentV1,
    /// The slot this controller started, if one is running: a restarted one never resumes it.
    progress: super::fault_matrix::dedicated_slots::SlotProgress,
}

impl FunnelDriver {
    pub fn new(
        campaign: &std::fs::File,
        intent: &ResearchIntentV1,
        profiles: Box<dyn ProfileHook + Send>,
        attempts: DriverStudyAttempts,
        blocker: fn(&ChildStudy) -> Option<&'static str>,
        rules: RuleRegistry,
    ) -> anyhow::Result<Self> {
        super::deploy_receipt::record_campaign_binary(campaign, intent.uid)?;
        let ledger = open_for_campaign(campaign, intent.uid, intent)?;
        let obligations = super::fault_matrix::ObligationPlanV1::for_intent(intent)?;
        Ok(Self {
            runner: StageRunner::new(ledger, obligations.scientific_attempt_limit(intent)),
            actions: intent.actions.clone(),
            executor: HostStudyExecutor::new(profiles, attempts),
            blocker,
            selection: None,
            cancelled: false,
            rules,
            gate: None,
            telemetry: None,
            monitor: None,
            resident: None,
            capture_root: None,
            slots: DedicatedSlots {
                campaign: campaign.try_clone()?,
                intent: intent.clone(),
                progress: Default::default(),
            },
        })
    }

    /// Add the blocker that decides, from the screen's results, which treatment studies can run.
    pub fn with_selection_blocker(mut self, selection: SelectionBlocker) -> Self {
        self.selection = Some(selection);
        self
    }

    /// Share the action gate the attempts arm, so the runtime can consult it.
    pub fn with_action_gate(mut self, gate: SharedActionGate) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Share the observer whose receipts each attempt keeps.
    pub fn with_telemetry(mut self, telemetry: SharedTelemetry) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// The switch a monitoring study asks through; the session loop follows it.
    pub fn with_monitor_switch(
        mut self,
        switch: super::monitor_switch::SharedMonitorSwitch,
    ) -> Self {
        self.monitor = Some(switch);
        self
    }

    pub fn monitor_switch(&self) -> Option<super::monitor_switch::SharedMonitorSwitch> {
        self.monitor.clone()
    }

    /// Share the observer whose windows each attempt keeps.
    pub fn with_resident(mut self, resident: super::resident_observer::SharedResident) -> Self {
        self.resident = Some(resident);
        self
    }

    pub fn resident(&self) -> Option<super::resident_observer::SharedResident> {
        self.resident.clone()
    }

    /// Share the study-owned capture root the declared managed capture writes under (Audit 37 section 3).
    pub fn with_capture_root(mut self, root: std::path::PathBuf) -> Self {
        self.capture_root = Some(root);
        self
    }

    pub fn capture_root(&self) -> Option<std::path::PathBuf> {
        self.capture_root.clone()
    }

    /// The controller journal archive the attempts hand to each action study (tests only).
    #[cfg(test)]
    pub(crate) fn provenance_archive(
        &self,
    ) -> Option<super::evidence_archive::SharedJournalArchive> {
        self.executor.attempts.provenance_archive()
    }

    /// Every scientific study is decided: run the reserved dedicated slots (none for the original plan), each once. A slot whose
    /// ownership is unresolved keeps the campaign; otherwise every slot is terminal and the campaign is done.
    fn settle_dedicated_slots(
        &mut self,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Step> {
        use super::{
            child_runner::StudyExecutor,
            fault_matrix::dedicated_slots::{Settled, settle_pending},
        };
        let slots = &mut self.slots;
        // The slots run over the campaign's own host, after its scientific studies (Audit 32 section 4), behind the
        // controller's own launch fence (Audit 34 section 3B).
        let backend = &mut self.executor.attempts;
        Ok(
            match settle_pending(
                &slots.campaign,
                slots.intent.uid,
                &slots.intent,
                backend,
                &mut slots.progress,
                fence,
            )? {
                Settled::Terminal => Step::Done,
                // A slot is running: the tick returns and the next one advances it. Its attempt's launch and seal move the
                // lease as a scientific attempt's do.
                Settled::Pending => match self.executor.take_step() {
                    Some(step @ (Step::Running(_) | Step::Sealed(_))) => step,
                    _ => Step::Waiting,
                },
                Settled::OwnershipUnresolved(code) => Step::OwnershipUnresolved(code),
            },
        )
    }

    /// A tick while a dedicated slot owns the campaign's driver (Audit 34 section 3C). Every scientific study is decided, so
    /// the scientific runner is not consulted: its health abort would be a bare host abort of a driver it does not own. A
    /// health halt settles the slot through its own driver and records it before the campaign stops; anything else is the
    /// slot's own bounded tick (its driver acts on the deadline and its reservation itself).
    fn tick_slot_phase(
        &mut self,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Step> {
        if self.executor.attempts.host_mut().health_blocked() {
            return Ok(match self.stop_slots() {
                Ok(()) => Step::Stopped(super::driver::FailureClass::Health),
                Err(reason) => Step::OwnershipUnresolved(reason),
            });
        }
        Ok(match self.settle_dedicated_slots(fence)? {
            // The slot's own driver ended it on a halt that arrived during this tick: the campaign stops for health all the
            // same, as it would from a scientific study.
            Step::Done if self.executor.attempts.host_mut().health_blocked() => {
                Step::Stopped(super::driver::FailureClass::Health)
            }
            step => step,
        })
    }

    pub fn telemetry(&self) -> Option<SharedTelemetry> {
        self.telemetry.clone()
    }

    pub fn action_gate(&self) -> Option<SharedActionGate> {
        self.gate.clone()
    }

    /// The shared attempt host, for the controller to feed its desktop observations.
    pub fn host_mut(&mut self) -> &mut (dyn AttemptHost + Send) {
        self.executor.attempts.host_mut()
    }

    #[cfg_attr(not(test), expect(dead_code, reason = "staged"))]
    pub fn dispositions(&self) -> Vec<Disposition> {
        self.runner.ledger().dispositions()
    }

    /// No study and no dedicated slot owns a driver: a running slot's launch is as owned as a study's.
    pub(crate) fn is_quiescent(&self) -> bool {
        self.executor.is_quiescent() && !self.executor.attempts.slot_running()
    }

    /// Request cancellation: the next tick settles the running attempt, restores the profile and
    /// ends the funnel without deciding what it prevented.
    pub fn cancel(&mut self) {
        self.cancelled = true;
    }

    /// A dedicated slot running when the campaign stops is settled through its own driver and its terminal record written (the
    /// slots not started are recorded cancelled) before anything else is released. `Err` keeps the ownership.
    fn stop_slots(&mut self) -> Result<(), &'static str> {
        if self.executor.attempts.abort_slot()? {
            match self.settle_dedicated_slots(&mut || {
                anyhow::bail!("a stopping campaign must not launch a dedicated slot")
            }) {
                Ok(Step::Done) => {}
                _ => return Err("DedicatedSlotRecordFailed"),
            }
        }
        Ok(())
    }

    /// Stop now (controller shutdown): settle, restore and prove it. `Err` is unproven.
    pub fn shutdown(&mut self) -> Result<(), &'static str> {
        self.stop_slots()?;
        self.runner
            .abort(&mut self.executor)
            .map_err(|_| "InterruptedDecisionPersistenceFailed")?
    }

    /// Take an urgent terminal cause observed while settling an interrupted child.
    pub(crate) fn take_terminal_failure(&mut self) -> Option<super::driver::FailureClass> {
        use super::child_runner::StudyExecutor;
        match self.executor.take_step() {
            Some(Step::Stopped(class)) => Some(class),
            Some(Step::Sealed(record)) => record.outcome.terminal_failure(),
            _ => None,
        }
    }

    /// One controller tick at the controller's own time, which also governs the child driver.
    pub fn tick_at(
        &mut self,
        now: u64,
        fence: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<Step> {
        self.executor.attempts.set_now(now);
        self.tick(fence)
    }

    /// One controller tick.
    pub fn tick(&mut self, fence: &mut dyn FnMut() -> anyhow::Result<()>) -> anyhow::Result<Step> {
        use super::child_runner::StudyExecutor;
        if self.cancelled {
            if let Err(reason) = self.stop_slots() {
                return Ok(Step::OwnershipUnresolved(reason));
            }
            return Ok(match self.runner.abort(&mut self.executor)? {
                Ok(()) => match self.executor.take_step() {
                    Some(step @ (Step::Stopped(_) | Step::Halted(_))) => step,
                    _ => Step::Cancelled,
                },
                Err("SettlementPending") => Step::SettlementPending,
                Err(reason) => Step::OwnershipUnresolved(reason),
            });
        }
        // A running dedicated slot's own terminal handling comes first, before any scientific health or accounting stop.
        if self.executor.attempts.slot_running() {
            return self.tick_slot_phase(fence);
        }
        // Publish every rule the ledger holds, so a confirmation's inputs can find its pilot's.
        if let Ok(mut registry) = self.rules.lock() {
            for study in self.runner.ledger().dispositions() {
                if let Some(rule) = self.runner.ledger().rule_of(&study.study_sha256) {
                    registry.insert(study.study_sha256, rule.clone());
                }
            }
        }
        let blocked = self.executor.attempts.host_mut().health_blocked();
        // A study whose least possible time already exceeds the active seconds left is decided, not started: it
        // would only run into the campaign's budget stop. The ceiling (the attempt limit) is not used to refuse work.
        let facts = match self.executor.attempts.time_facts() {
            Ok(facts) => facts,
            // The campaign's own spend cannot be read: stop visibly rather than plan against a guess of zero.
            Err(code) => return Ok(Step::Halted(code)),
        };
        let (blocker, selection) = (self.blocker, self.selection.as_ref());
        // Only an optional study is ever refused by the reserve, and an optional study is not part of the required sum,
        // so one floor taken before the step serves every study the step considers.
        let mandatory_floor = self.runner.ledger().undecided_mandatory_floor("", facts);
        let required = self
            .runner
            .ledger()
            .required_action(facts)
            .map(str::to_owned);
        let bytes = self
            .executor
            .attempts
            .byte_facts(self.runner.ledger().spent_attempts());
        let mandatory_attempts = self.runner.ledger().undecided_mandatory_attempts("", facts);
        let controls: Vec<super::ResearchAction> = self
            .actions
            .iter()
            .copied()
            .filter(|action| self.runner.ledger().pressure_control_needed(*action))
            .collect();
        let sink = self.runner.ledger().facts_sink();
        let combined = |study: &ChildStudy| {
            let control = matches!(study.stage, super::child_study::Stage::PressureControl(_));
            if let super::child_study::Stage::PressureControl(action) = study.stage
                && !controls.contains(&action)
            {
                return Some("PressureControlNotNeeded");
            }
            let reason = blocker(study)
                .or_else(|| selection.and_then(|select| select(study)))
                .or_else(|| {
                    (super::child_study::time_feasibility(study, facts)
                        == super::child_study::TimeFeasibility::Impossible)
                        .then_some("DeferredActiveTime")
                })
                // An optional study is re-judged at every tick, so at each safe boundary: it is deferred when its worst
                // case would eat into what the mandatory work and the terminal verification still need.
                .or_else(|| {
                    super::child_study::would_consume_the_mandatory_reserve(
                        study,
                        facts,
                        mandatory_floor,
                        control || required.as_deref() == Some(study.study_sha256.as_str()),
                    )
                    .then_some("DeferredMandatoryReserve")
                })
                .or_else(|| {
                    super::child_study::would_consume_the_evidence_reserve(
                        study,
                        bytes,
                        mandatory_attempts,
                        control || required.as_deref() == Some(study.study_sha256.as_str()),
                    )
                    .then_some("DeferredEvidenceReserve")
                });
            // A resource deferral is recorded with the facts it was decided from, so a verifier can recompute it.
            if let Some(reason) = reason
                && super::decision_facts::REPLAYABLE_REASONS.contains(&reason)
                && let Ok(mut sink) = sink.lock()
            {
                let exempt = control || required.as_deref() == Some(study.study_sha256.as_str());
                sink.insert(
                    study.study_sha256.clone(),
                    super::decision_facts::DecisionFactsV1::capture(
                        facts,
                        mandatory_floor,
                        exempt,
                        bytes,
                        mandatory_attempts,
                    ),
                );
            }
            reason
        };
        let step =
            self.runner
                .step_fenced(&mut self.executor, &combined, &mut || blocked, fence)?;
        let inner = self.executor.take_step();
        Ok(match step {
            RunnerStep::Halted(code) => match inner {
                Some(Step::Stopped(class)) => Step::Stopped(class),
                _ if blocked => Step::Stopped(super::driver::FailureClass::Health),
                _ => Step::Halted(code),
            },
            RunnerStep::OwnershipUnresolved(code) => Step::OwnershipUnresolved(code),
            RunnerStep::Done => self.settle_dedicated_slots(fence)?,
            // While a study runs, and on the tick that finishes one, the inner driver's step moves
            // the lease. A campaign-level ending from inside a study ends the campaign; the
            // study's own completion (`Done`) is not the campaign's.
            RunnerStep::Pending | RunnerStep::Ran { .. } => match inner {
                Some(
                    ended @ (Step::Expired
                    | Step::ActiveBudgetExhausted
                    | Step::Cancelled
                    | Step::SettlementPending
                    | Step::Halted(_)
                    | Step::Stopped(_)
                    | Step::OwnershipUnresolved(_)),
                ) => ended,
                Some(Step::Done) | None => Step::Waiting,
                Some(ongoing) => ongoing,
            },
        })
    }
}
