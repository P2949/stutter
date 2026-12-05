//! Persisting a study's end: telemetry receipts (frozen under the observer's lock, written outside it,
//! acknowledged once durable) and a settled attempt's accounting and outcome.

use super::{
    super::{
        action_child::ActionChildScope,
        action_coverage::ABSTENTION_RECORD,
        child_study::{ChildStudy, Stage},
        report_store::write_new,
        study_executor::AttemptsOutcome,
    },
    DriverStudyAttempts, STUDIES_DIR, StudyInputs, dir_name, open_dir,
};

impl DriverStudyAttempts {
    /// An Action study arms the gate (once) on the game process the host has sighted and attested,
    /// authorizing only that study's action, for the rest of the campaign's window.
    pub(super) fn arm_gate_for(&mut self, study: &ChildStudy) {
        let (Some(gate), Some(action)) = (&self.gate, study.stage.gated_action()) else {
            return;
        };
        if self.armed_for.as_deref() != Some(study.study_sha256.as_str())
            && let Some(target) = self.host.game_process()
        {
            let scope = ActionChildScope::new([action], target, self.parent.deadline_unix_seconds);
            if gate.lock().is_ok_and(|mut gate| gate.arm(scope)) {
                self.armed_for = Some(study.study_sha256.clone());
                self.armed_target = Some(target);
            }
        } else if let Some(target) = self.host.game_process()
            && self.armed_target != Some(target)
            && gate.lock().is_ok_and(|mut gate| gate.rebind(target))
        {
            // A later attempt is a new game process: the action is scoped to that process alone,
            // never inherited from the previous launch.
            self.armed_target = Some(target);
        }
        // In a treatment study the action may be applied only while an attempt treated On runs; this
        // is set after arming, which starts from permitting.
        let admitted = self.host.scene_admits();
        if !admitted {
            // A scene that is not confirmed, or is gone, admits no action: the gate permits nothing further and what it
            // already holds is restored by the ordinary settlement.
            if let Ok(mut gate) = gate.lock() {
                gate.set_attempt_on(false);
            }
        } else if self.treatment_study {
            let on = self.host.attempt_treatment() == Some(super::super::Treatment::On);
            // In a pressure control the action may be applied only while the campaign's load runs.
            let on = on
                && (!matches!(study.stage, Stage::PressureControl(_)) || self.pressure_loading());
            if let Ok(mut gate) = gate.lock() {
                gate.set_attempt_on(on);
            }
        } else if let Ok(mut gate) = gate.lock() {
            gate.set_attempt_on(true);
        }
    }
    /// Replace how a game process's witness is read.
    #[cfg(test)]
    pub(super) fn with_witness_reader(
        mut self,
        reader: super::super::feature_proof::WitnessReader,
    ) -> Self {
        self.witness_of = reader;
        self
    }

    /// Keep every attempt's telemetry receipt beside the study (write-once; a conflicting file means
    /// the receipts cannot be recorded and the study simply has none).
    pub(super) fn record_telemetry(&self, study: &ChildStudy) -> anyhow::Result<()> {
        let Some(telemetry) = &self.telemetry else {
            return Ok(());
        };
        // Freeze the batch under the lock, persist outside it, acknowledge exactly that batch.
        let receipts = telemetry
            .lock()
            .map_err(|_| anyhow::anyhow!("the telemetry observer is poisoned"))?
            .freeze_receipts();
        if receipts.is_empty() {
            return Ok(());
        }
        // A receipt that cannot be made durable is an evidence failure, not a quiet omission.
        let studies = open_dir(&self.campaign, STUDIES_DIR)?;
        let dir = open_dir(&studies, dir_name(study))?;
        let bytes = serde_json::to_vec_pretty(&receipts)?;
        match write_new(&dir, "telemetry-receipts.json", &bytes) {
            Ok(()) => {}
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                anyhow::ensure!(
                    crate::autotune::research::report_store::read_private(
                        &dir,
                        "telemetry-receipts.json",
                        self.parent.uid
                    )? == bytes,
                    "telemetry receipts not recorded: the existing receipts differ"
                );
            }
            Err(error) => return Err(error.context("telemetry receipts not recorded")),
        }
        telemetry
            .lock()
            .map_err(|_| anyhow::anyhow!("the telemetry observer is poisoned"))?
            .acknowledge(receipts.len());
        Ok(())
    }

    /// What the game itself reported of a feature study's factor across its completed attempts (frame
    /// generation and the upscaler appear in the native context); `None` for any other study.
    pub(super) fn feature_functional(
        &self,
        study: &ChildStudy,
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> Option<super::super::functional_probe::Functional> {
        let Stage::Feature(factor) = study.stage else {
            return None;
        };
        let mut attempts = Vec::new();
        for (slot, item) in evidence {
            // Which treatment an attempt ran is known only where it was observed.
            let Some((treatment, _)) = self.feature_observed.get(slot) else {
                return Some(super::super::functional_probe::Functional::Unproven);
            };
            attempts.push((
                *treatment,
                item.native_completion
                    .as_deref()
                    .and_then(|native| native.context.as_ref()),
            ));
        }
        Some(super::super::functional_probe::probe(factor, &attempts))
    }

    /// Whether every completed attempt of a feature study showed its own treatment in the game
    /// process's environment (and both treatments ran). `None` for any other study.
    pub(super) fn feature_activation(&self, study: &ChildStudy, completed: u32) -> Option<bool> {
        matches!(study.stage, Stage::Feature(_)).then(|| {
            let both = [super::super::Treatment::Off, super::super::Treatment::On]
                .iter()
                .all(|wanted| self.feature_observed.values().any(|(t, _)| t == wanted));
            both && self.feature_observed.len() as u32 >= completed
                && self.feature_observed.values().all(|(_, reached)| *reached)
        })
    }

    /// Record a settled attempt's accounting and outcome. The driver is retained on failure, with the
    /// original terminal disposition, so a retry persists the same end and never re-drives it.
    pub(super) fn persist_end(
        &mut self,
        study: &ChildStudy,
    ) -> anyhow::Result<Option<AttemptsOutcome>> {
        let Some((halted, terminal_failure)) = self.pending_end else {
            return Ok(None);
        };
        let Some((_, driver)) = self.running.as_ref() else {
            self.pending_end = None;
            return Ok(None);
        };
        // What this child used is recorded before anything else is decided about it, so the next
        // child starts from the campaign's true spend; unrecorded fails closed.
        let result = self
            .record_budget(study, driver)
            .and_then(|()| self.outcome(study, driver, halted, terminal_failure));
        match result {
            Ok(outcome) => {
                self.running = None;
                self.pending_end = None;
                self.persist_failures = 0;
                self.applied_settings.clear();
                Ok(Some(outcome))
            }
            Err(error) => {
                self.persist_failures += 1;
                Err(error)
            }
        }
    }

    /// What the gate saw during an Action study: an applied action, decided, with its restoration
    /// proven. Anything less (nothing applied, or an action still outstanding) is not evidence.
    /// As above, and whether the action study justified abstaining: the gate armed, nothing was applied or
    /// left outstanding, every granted action (none) restored, and that was made durable beside the study.
    pub(super) fn stage_evidence(
        &self,
        study: &ChildStudy,
        completed: u32,
    ) -> (Option<bool>, bool) {
        let (Some(gate), Some(_)) = (&self.gate, study.stage.gated_action()) else {
            return (None, false);
        };
        let Some((evidence, tokens)) = gate.lock().ok().map(|mut gate| {
            let evidence = gate.disarm();
            (evidence, gate.outstanding_tokens())
        }) else {
            return (None, false);
        };
        // What the gate applied, and the worker's tokens as read now, are recorded for every study it was armed for, so
        // that verification never takes the lack of a receipt for the lack of an apply. A first record stands if sealing
        // is retried; a study with no record at all cannot qualify.
        let ledger = super::super::action_coverage::MUTATION_LEDGER;
        let recorded = self
            .write_study_record(
                study,
                ledger,
                &serde_json::json!({
                    "clean": evidence.clean,
                    "settled": evidence.settled.len(),
                    "receipts": evidence.receipts.len(),
                    "tokens": tokens,
                }),
            )
            .is_ok()
            || self.study_has(study, ledger);
        if !recorded {
            return (Some(false), false);
        }
        // The receipts must be durable beside the study, where an independent verification reads them:
        // a failed or conflicting write is a failed qualification, never a silent one.
        let durable = !evidence.receipts.is_empty()
            && self
                .write_receipts(study, &evidence.receipts_json())
                .is_ok();
        let qualified = evidence.clean
            && !evidence.settled.is_empty()
            && evidence.kernel_state_proven
            && durable;
        // Nothing applied, nothing outstanding and nothing to restore: the controller abstained for the whole
        // study. That is recorded (and replayed) as its own disposition, never as a qualified action.
        let abstained = !qualified
            && evidence.receipts.is_empty()
            && evidence.settled.is_empty()
            && evidence.clean
            && self
                .write_study_record(
                    study,
                    ABSTENTION_RECORD,
                    &serde_json::json!({ "completed": completed, "applied": 0 }),
                )
                .is_ok();
        (Some(qualified), abstained)
    }

    /// The gate's stage evidence, checked against what independent verification will replay. The live gate proved an
    /// action was applied and restored; whether it was applied on every attempt the schedule treated, each attributed
    /// to its own process, is decided by the very function the replay uses, so a partly applied action is never
    /// live-qualified and then contradicted at verification.
    pub(super) fn action_stage_evidence(
        &self,
        study: &ChildStudy,
        completed: u32,
        study_dir: &std::fs::File,
        intent: &super::super::ResearchIntentV1,
        evidence: &std::collections::BTreeMap<u32, super::super::report::AttemptEvidenceV1>,
    ) -> (Option<bool>, bool) {
        let (gate, abstained) = self.stage_evidence(study, completed);
        let checked = match (study.stage.gated_action(), gate) {
            (Some(action), Some(true)) => Some(super::super::child_judgement::action_replay(
                study_dir,
                self.parent.uid,
                self.parent.uid,
                action,
                intent,
                evidence,
            )),
            (_, other) => other,
        };
        // An abstention also needs the planner's own observation that it watched every attempt and never proposed the
        // action: no receipts alone is not evidence that none was indicated.
        let abstained = abstained
            && matches!(study.stage, Stage::Action(action)
                if super::super::child_judgement::planner_observation_valid(
                    study_dir, self.parent.uid, action, evidence));
        (checked, abstained)
    }

    /// Whether the study already holds the named record.
    fn study_has(&self, study: &ChildStudy, name: &str) -> bool {
        open_dir(&self.campaign, STUDIES_DIR)
            .and_then(|studies| open_dir(&studies, dir_name(study)))
            .is_ok_and(|dir| {
                super::super::report_store::read_private(&dir, name, self.parent.uid).is_ok()
            })
    }

    /// A small JSON record beside the study, write-once; an existing one must be byte-identical.
    fn write_study_record(
        &self,
        study: &ChildStudy,
        name: &str,
        value: &serde_json::Value,
    ) -> anyhow::Result<()> {
        let studies = open_dir(&self.campaign, STUDIES_DIR)?;
        let dir = open_dir(&studies, dir_name(study))?;
        let bytes = serde_json::to_vec_pretty(value)?;
        match write_new(&dir, name, &bytes) {
            Ok(()) => Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                anyhow::ensure!(
                    super::super::report_store::read_private(&dir, name, self.parent.uid)? == bytes,
                    "the recorded study record differs"
                );
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// The settings digests the applied profile left, recorded once beside the study (an existing record
    /// wins), and returned; empty when no profile was applied.
    pub(super) fn settings_receipt(
        &self,
        study_dir: &std::fs::File,
    ) -> anyhow::Result<Vec<String>> {
        use crate::autotune::research::init_receipt::{
            SETTINGS_RECEIPT, read_settings_receipt, settings_receipt_bytes,
        };
        if !self.applied_settings.is_empty() {
            match write_new(
                study_dir,
                SETTINGS_RECEIPT,
                &settings_receipt_bytes(&self.applied_settings)?,
            ) {
                Ok(()) => return Ok(self.applied_settings.clone()),
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(crate::autotune::research::report_store::read_private(
            study_dir,
            SETTINGS_RECEIPT,
            self.parent.uid,
        )
        .ok()
        .and_then(|bytes| read_settings_receipt(&bytes))
        .unwrap_or_default())
    }

    /// A feature study's per-attempt observation, recorded once beside the study (an existing record wins).
    pub(super) fn feature_receipt(
        &self,
        study_dir: &std::fs::File,
        study: &ChildStudy,
    ) -> anyhow::Result<()> {
        if self.feature_observed.is_empty() {
            return Ok(());
        }
        // The kernel's witness of each attempt's game process, for the per-factor backend proof (write-once).
        if let Stage::Feature(factor) = study.stage {
            let rows: Vec<_> = self
                .feature_witness
                .iter()
                .map(|(slot, (treatment, process, witness, _))| {
                    (*slot, *treatment, *process, witness.clone())
                })
                .collect();
            let bytes = super::super::feature_proof::record_bytes(factor, &rows);
            match write_new(study_dir, super::super::feature_proof::FILE, &bytes) {
                Ok(()) => {}
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
        let bytes =
            crate::autotune::research::init_receipt::feature_receipt_bytes(&self.feature_observed)?;
        match write_new(
            study_dir,
            crate::autotune::research::init_receipt::FEATURE_RECEIPT,
            &bytes,
        ) {
            Ok(()) => Ok(()),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) =>
            {
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// The initialization observation, recorded once beside the study so an independent verification reads
    /// exactly what the live judgement stood on. An existing record wins (a retry never re-decides it).
    pub(super) fn init_receipt(&self, study_dir: &std::fs::File) -> anyhow::Result<Option<bool>> {
        let arms: Vec<&str> = self
            .parent
            .prefix_init_arms
            .iter()
            .map(|arm| arm.dir_name())
            .collect();
        if let Some(observed) = self.init_observed {
            let bytes =
                serde_json::to_vec(&serde_json::json!({ "arms": arms, "all_warm": observed }))?;
            match write_new(
                study_dir,
                crate::autotune::research::init_receipt::INIT_RECEIPT,
                &bytes,
            ) {
                Ok(()) => return Ok(Some(observed)),
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::AlreadyExists) => {}
                Err(error) => return Err(error),
            }
        }
        match crate::autotune::research::report_store::read_private(
            study_dir,
            crate::autotune::research::init_receipt::INIT_RECEIPT,
            self.parent.uid,
        ) {
            Ok(bytes) => Ok(crate::autotune::research::init_receipt::read_init_receipt(
                &bytes, &arms,
            )),
            Err(_) => Ok(None),
        }
    }
}

impl DriverStudyAttempts {
    /// The study's inputs, frozen the first time they are asked for and returned unchanged afterwards, so the
    /// profile application, the attempt count and the child intent can never be made from different selections.
    pub(super) fn frozen_inputs(&mut self, study: &ChildStudy) -> anyhow::Result<StudyInputs> {
        if let Some((digest, arms, rule)) = &self.frozen
            && *digest == study.study_sha256
        {
            return Ok(StudyInputs {
                arms: arms.clone(),
                rule: rule.clone(),
            });
        }
        let fresh = (self.select_arms)(study)?;
        self.frozen = Some((
            study.study_sha256.clone(),
            fresh.arms.clone(),
            fresh.rule.clone(),
        ));
        Ok(fresh)
    }

    /// As `frozen_inputs`, and the selection read once more now that the child is created must still be the same:
    /// anything that changed between profile application and launch fails the study instead of running it.
    pub(super) fn verified_inputs(&mut self, study: &ChildStudy) -> anyhow::Result<StudyInputs> {
        let frozen = self.frozen_inputs(study)?;
        let again = (self.select_arms)(study)?;
        anyhow::ensure!(
            again.arms == frozen.arms && again.rule == frozen.rule,
            "SelectionChangedAfterItWasFrozen"
        );
        Ok(frozen)
    }
}

/// What the active-time admission is decided from: the active seconds left, and the least and the most one attempt of
/// each kind can take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimeFacts {
    pub remaining: u64,
    /// The fewest builds a pilot can run: the smallest viable count its decided screens kept, and two (the least a pilot
    /// can compare) while none is decided.
    pub pilot_arms: u32,
    pub short_min: u64,
    pub long_min: u64,
    pub short_max: u64,
    pub long_max: u64,
}

/// A floor on how long one short benchmark attempt can take (launch, the fixed scene, settlement): a study whose
/// even this minimum cannot fit the remaining active time is certain to overrun.
pub(crate) const MIN_SHORT_ATTEMPT_SECONDS: u64 = 60;

/// How long the host waits for a finished attempt's process tree to be proven gone. It is spent after the attempt's own
/// limit, so the worst case of an attempt includes it.
pub(crate) const SETTLE_WINDOW_SECONDS: u64 = 120;

impl DriverStudyAttempts {
    /// The evidence bytes the campaign has written and what an attempt has cost so far, if any attempt has been
    /// recorded; with none there is no cost to price the reserve at.
    pub(crate) fn byte_facts(
        &self,
        attempts_spent: u32,
    ) -> Option<super::super::child_study::ByteFacts> {
        let studies = open_dir(&self.campaign, STUDIES_DIR).ok()?;
        let spent = super::super::campaign_budget::spent(
            &studies,
            self.parent.uid,
            u64::from(self.parent.max_active_seconds),
        )
        .ok()?;
        let attempts = u64::from(attempts_spent);
        (attempts > 0).then(|| super::super::child_study::ByteFacts {
            used: spent.evidence_bytes,
            cap: super::super::fault_matrix::ObligationPlanV1::for_intent(&self.parent)
                .map(|plan| plan.scientific_evidence_bytes(&self.parent))
                .unwrap_or(0),
            per_attempt: spent.evidence_bytes.div_ceil(attempts),
        })
    }
}

impl DriverStudyAttempts {
    /// What the active-time admission needs, as plain numbers: the active seconds left in the campaign (its
    /// authorization less what the recorded children spent) and the least one attempt of the short and the long
    /// kind can take. A long attempt takes at least the authorized work unit's own length.
    pub(crate) fn time_facts(&self) -> Result<TimeFacts, &'static str> {
        // No studies directory yet is a campaign that has spent nothing; any other failure to read what was spent is
        // unknown, and unknown spend is never treated as none.
        let spent = match open_dir(&self.campaign, STUDIES_DIR) {
            Ok(studies) => {
                super::super::campaign_budget::spent(
                    &studies,
                    self.parent.uid,
                    u64::from(self.parent.max_active_seconds),
                )
                .map_err(|_| "BudgetEvidenceUnreadable")?
                .active_seconds
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(_) => return Err("BudgetEvidenceUnreadable"),
        };
        let obligations = super::super::fault_matrix::ObligationPlanV1::for_intent(&self.parent)
            .map_err(|_| "FaultObligationPlanInvalid")?;
        let active_left =
            u64::from(obligations.scientific_active_seconds(&self.parent)).saturating_sub(spent);
        // The wall-clock deadline bounds it as well: time left to the authorization's end is never more than what a study
        // can still use. Without a sampled clock only the active budget applies.
        let wall_left = self.override_now.map_or(u64::MAX, |now| {
            self.parent.deadline_unix_seconds.saturating_sub(now)
        });
        let remaining = active_left.min(wall_left);
        // A long attempt also pays for its session: readiness before the work unit and the teardown proof after it, each
        // bounded by the settlement window, with the teardown already part of `long_max`.
        let long_min = self.parent.long_work_unit.as_ref().map_or(
            u64::from(
                self.parent
                    .long_attempt_seconds
                    .unwrap_or(self.parent.max_attempt_seconds),
            ),
            |unit| u64::from(unit.duration_seconds),
        );
        let long_min = long_min.saturating_add(SETTLE_WINDOW_SECONDS);
        let pilot_arms = super::super::child_study::plan(&self.parent)
            .unwrap_or_default()
            .iter()
            .filter(|study| study.stage == super::super::child_study::Stage::Screen)
            .filter_map(|screen| {
                let fps = super::super::arm_selection::screen_fps(
                    &self.campaign,
                    self.parent.uid,
                    screen,
                )
                .ok()?;
                u32::try_from(super::super::arm_selection::viable_sources(&self.parent, &fps).len())
                    .ok()
            })
            .min()
            .unwrap_or(2)
            .max(2);
        Ok(TimeFacts {
            remaining,
            pilot_arms,
            short_min: MIN_SHORT_ATTEMPT_SECONDS,
            long_min,
            short_max: u64::from(self.parent.max_attempt_seconds) + SETTLE_WINDOW_SECONDS,
            long_max: u64::from(
                self.parent
                    .long_attempt_seconds
                    .unwrap_or(self.parent.max_attempt_seconds),
            ) + SETTLE_WINDOW_SECONDS.max(long_min),
        })
    }
}
