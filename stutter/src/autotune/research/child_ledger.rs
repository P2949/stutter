//! Durable, restart-safe record of the child-study funnel. Every decision about a planned study
//! (qualified, unqualified, failed, deferred for budget, blocked) is one immutable, hash-chained
//! record in the campaign directory, so a restarted controller resumes at the first study without a
//! record, a tampered or reordered ledger is refused, and no study is silently dropped or run twice.

use std::{collections::BTreeMap, fs::File};

use serde::{Deserialize, Serialize};

use super::{
    child_study::{ChildStudy, NextStudy, Profile, Stage, StudyResult, next_study},
    pilot_rule::FrozenConfirmationRule,
    report_store::{read_private, write_new},
};

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";
const MAX_RECORDS: usize = 256;
const FAULT_OBLIGATIONS_FILE: &str = "fault-obligations.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    seq: u32,
    study_sha256: String,
    result: StudyResult,
    /// Machine-readable cause (for example `BlockedProfileApplier`), empty when none applies.
    reason: String,
    /// Attempts this study consumed (zero for a decision made without running it).
    #[serde(default)]
    attempts_used: u32,
    /// The confirmation rule a qualified pilot froze (digest-bound; absent for other studies).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rule: Option<FrozenConfirmationRule>,
    /// What a resource deferral was decided from (absent for other decisions and for records from before it existed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    facts: Option<super::decision_facts::DecisionFactsV1>,
    /// The record schema: 2 is current and requires a replayable resource deferral to carry its facts; 0 (absent) is a
    /// record from before they were required, which is legacy and unproven, never silently equal to a proven one.
    #[serde(default, skip_serializing_if = "is_legacy_version")]
    version: u8,
    /// SHA-256 of the previous record's bytes (all zeros for the first).
    prev_sha256: String,
}

const CURRENT_VERSION: u8 = 2;

fn is_legacy_version(version: &u8) -> bool {
    *version == 0
}

/// Verify plan order and prerequisites independently of a record's claimed result.
fn validate_next(
    plan: &[ChildStudy],
    results: &BTreeMap<String, (StudyResult, String)>,
    record: &Record,
) -> anyhow::Result<()> {
    let study = plan
        .get(results.len())
        .ok_or_else(|| anyhow::anyhow!("ledger has more decisions than its plan"))?;
    anyhow::ensure!(
        study.study_sha256 == record.study_sha256,
        "ledger decision is out of plan order"
    );
    let prior = results
        .iter()
        .map(|(digest, (result, _))| (digest.clone(), *result))
        .collect();
    let ready = super::child_study::ready_to_start(study, &prior).is_ok();
    if record.result == StudyResult::Blocked {
        anyhow::ensure!(!record.reason.is_empty(), "blocked decision has no reason");
        anyhow::ensure!(
            (record.reason == "PredecessorNotQualified") != ready,
            "blocked decision contradicts its prerequisites"
        );
    } else {
        anyhow::ensure!(ready, "ledger decision has an unqualified prerequisite");
    }
    if record.result == StudyResult::Qualified {
        anyhow::ensure!(
            record.attempts_used >= study.min_attempts,
            "qualified study has insufficient attempts"
        );
        if matches!(study.stage, Stage::Pilot) {
            anyhow::ensure!(record.rule.is_some(), "qualified pilot has no frozen rule");
        }
    }
    if matches!(
        record.result,
        StudyResult::Blocked | StudyResult::DeferredBudget
    ) {
        anyhow::ensure!(
            record.attempts_used == 0,
            "unexecuted decision claims attempts"
        );
    }
    if let Some(rule) = &record.rule {
        anyhow::ensure!(
            matches!(study.stage, super::child_study::Stage::Pilot)
                && record.result == StudyResult::Qualified
                && rule.is_consistent(),
            "only a qualified pilot may record a rule"
        );
    }
    Ok(())
}

/// One planned study and what became of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Disposition {
    pub study_sha256: String,
    pub profile: Profile,
    pub stage: Stage,
    /// `None` means the study has no decision yet (never started).
    pub result: Option<StudyResult>,
    pub reason: String,
}

pub struct ChildLedger {
    dir: File,
    plan: Vec<ChildStudy>,
    results: BTreeMap<String, (StudyResult, String)>,
    attempts: BTreeMap<String, u32>,
    rules: BTreeMap<String, FrozenConfirmationRule>,
    tip: String,
    next_seq: u32,
    /// Attempts the recorded studies consumed, so the budget survives a restart.
    spent: u32,
    max_attempts: Option<u32>,
    /// Facts a producer noted for the study it is about to defer, taken into the record when it is written.
    facts_sink:
        std::sync::Arc<std::sync::Mutex<BTreeMap<String, super::decision_facts::DecisionFactsV1>>>,
    /// Facts recorded with decisions already made.
    facts: BTreeMap<String, super::decision_facts::DecisionFactsV1>,
}

fn name(seq: u32) -> String {
    format!("{seq:04}.json")
}

impl ChildLedger {
    /// Open the ledger directory and verify every record: canonical names without gaps, a valid
    /// hash chain, only planned studies and at most one decision per study.
    #[cfg(test)]
    pub fn open(dir: File, uid: u32, plan: Vec<ChildStudy>) -> anyhow::Result<Self> {
        Self::open_with_limit(dir, uid, plan, None)
    }

    fn open_with_limit(
        dir: File,
        uid: u32,
        plan: Vec<ChildStudy>,
        max_attempts: Option<u32>,
    ) -> anyhow::Result<Self> {
        let mut seqs: Vec<u32> = Vec::new();
        for entry in std::fs::read_dir(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&dir)
        ))? {
            let file = entry?
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 ledger entry"))?;
            if file == FAULT_OBLIGATIONS_FILE {
                continue;
            }
            let seq = file
                .strip_suffix(".json")
                .and_then(|stem| stem.parse::<u32>().ok())
                .filter(|seq| file == name(*seq))
                .ok_or_else(|| anyhow::anyhow!("unexpected ledger entry"))?;
            seqs.push(seq);
            anyhow::ensure!(seqs.len() <= MAX_RECORDS, "excessive ledger");
        }
        seqs.sort_unstable();
        let mut ledger = Self {
            dir,
            plan,
            results: BTreeMap::new(),
            attempts: BTreeMap::new(),
            rules: BTreeMap::new(),
            tip: GENESIS.to_owned(),
            next_seq: 0,
            spent: 0,
            max_attempts,
            facts_sink: Default::default(),
            facts: BTreeMap::new(),
        };
        for (expected, seq) in seqs.into_iter().enumerate() {
            anyhow::ensure!(seq as usize == expected, "gap in the ledger");
            let bytes = read_private(&ledger.dir, &name(seq), uid)?;
            let record: Record = serde_json::from_slice(&bytes)?;
            anyhow::ensure!(
                record.seq == seq && record.prev_sha256 == ledger.tip,
                "ledger chain is broken"
            );
            anyhow::ensure!(
                ledger
                    .plan
                    .iter()
                    .any(|study| study.study_sha256 == record.study_sha256),
                "ledger names a study that is not in the plan"
            );
            validate_next(&ledger.plan, &ledger.results, &record)?;
            anyhow::ensure!(
                record.version < CURRENT_VERSION
                    || record.facts.is_some()
                    || !super::decision_facts::REPLAYABLE_REASONS.contains(&record.reason.as_str()),
                "a current resource deferral carries no facts"
            );
            if let Some(facts) = record.facts.clone() {
                let study = ledger
                    .plan
                    .iter()
                    .find(|study| study.study_sha256 == record.study_sha256)
                    .ok_or_else(|| {
                        anyhow::anyhow!("ledger names a study that is not in the plan")
                    })?;
                anyhow::ensure!(
                    facts.replays(study, &record.reason),
                    "a deferral contradicts the facts recorded with it"
                );
                ledger.facts.insert(record.study_sha256.clone(), facts);
            }
            ledger
                .attempts
                .insert(record.study_sha256.clone(), record.attempts_used);
            if let Some(rule) = record.rule.clone() {
                anyhow::ensure!(
                    record.result == StudyResult::Qualified && rule.is_consistent(),
                    "the ledger holds a rule that no qualified pilot could have frozen"
                );
                ledger.rules.insert(record.study_sha256.clone(), rule);
            }
            anyhow::ensure!(
                ledger
                    .results
                    .insert(record.study_sha256, (record.result, record.reason))
                    .is_none(),
                "a study has two decisions"
            );
            ledger.tip = stutter_core::hash::sha256_hex(&bytes);
            ledger.next_seq = seq + 1;
            ledger.spent = ledger.checked_spend(record.attempts_used)?;
        }
        Ok(ledger)
    }

    /// Record a decision made without running the study (it consumed no attempts).
    pub fn record(
        &mut self,
        study: &ChildStudy,
        result: StudyResult,
        reason: &str,
    ) -> anyhow::Result<()> {
        self.record_run(study, result, reason, 0)
    }

    /// Where a producer notes the facts of a deferral it is about to return, keyed by the study's digest.
    pub(crate) fn facts_sink(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<BTreeMap<String, super::decision_facts::DecisionFactsV1>>>
    {
        self.facts_sink.clone()
    }

    /// The facts recorded with a study's deferral, if it has any (older records carry none).
    #[cfg(test)]
    pub(crate) fn facts_of(
        &self,
        study_sha256: &str,
    ) -> Option<&super::decision_facts::DecisionFactsV1> {
        self.facts.get(study_sha256)
    }

    /// Attempts the recorded studies have consumed so far.
    pub fn spent_attempts(&self) -> u32 {
        self.spent
    }

    pub(crate) fn attempts_for(&self, study_sha256: &str) -> Option<u32> {
        self.attempts.get(study_sha256).copied()
    }

    fn checked_spend(&self, attempts: u32) -> anyhow::Result<u32> {
        let total = self
            .spent
            .checked_add(attempts)
            .ok_or_else(|| anyhow::anyhow!("ledger attempt count overflow"))?;
        anyhow::ensure!(
            self.max_attempts.is_none_or(|limit| total <= limit),
            "ledger exceeds authorized attempts"
        );
        Ok(total)
    }

    /// Record one decision and the attempts the study consumed. A study decided already, or not in
    /// the plan, is refused.
    pub fn record_run(
        &mut self,
        study: &ChildStudy,
        result: StudyResult,
        reason: &str,
        attempts_used: u32,
    ) -> anyhow::Result<()> {
        self.record_run_with_rule(study, result, reason, attempts_used, None)
    }

    /// The rule a qualified pilot froze, once recorded.
    pub fn rule_of(&self, study_sha256: &str) -> Option<&FrozenConfirmationRule> {
        self.rules.get(study_sha256)
    }

    /// As `record_run`, also recording the confirmation rule a qualified pilot froze.
    pub fn record_run_with_rule(
        &mut self,
        study: &ChildStudy,
        result: StudyResult,
        reason: &str,
        attempts_used: u32,
        rule: Option<FrozenConfirmationRule>,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.plan
                .iter()
                .any(|planned| planned.study_sha256 == study.study_sha256),
            "study is not in the plan"
        );
        anyhow::ensure!(
            !self.results.contains_key(&study.study_sha256),
            "study already has a decision"
        );
        // A resource deferral carries the facts its producer noted, and they must replay it before it is written.
        let facts = if super::decision_facts::REPLAYABLE_REASONS.contains(&reason) {
            self.facts_sink
                .lock()
                .ok()
                .and_then(|mut sink| sink.remove(&study.study_sha256))
        } else {
            None
        };
        anyhow::ensure!(
            facts.is_some() || !super::decision_facts::REPLAYABLE_REASONS.contains(&reason),
            "a resource deferral cannot be recorded without the facts it was decided from"
        );
        if let Some(facts) = facts.as_ref() {
            anyhow::ensure!(
                facts.replays(study, reason),
                "a deferral contradicts the facts it was decided from"
            );
        }
        let record = Record {
            seq: self.next_seq,
            study_sha256: study.study_sha256.clone(),
            result,
            reason: reason.chars().take(64).collect(),
            attempts_used,
            rule: rule.clone(),
            facts,
            version: CURRENT_VERSION,
            prev_sha256: self.tip.clone(),
        };
        validate_next(&self.plan, &self.results, &record)?;
        let spent = self.checked_spend(attempts_used)?;
        let bytes = serde_json::to_vec(&record)?;
        write_new(&self.dir, &name(record.seq), &bytes)?;
        self.tip = stutter_core::hash::sha256_hex(&bytes);
        self.next_seq += 1;
        self.spent = spent;
        self.attempts
            .insert(record.study_sha256.clone(), attempts_used);
        if let Some(facts) = record.facts.clone() {
            self.facts.insert(record.study_sha256.clone(), facts);
        }
        if let Some(rule) = rule {
            self.rules.insert(study.study_sha256.clone(), rule);
        }
        self.results
            .insert(record.study_sha256, (record.result, record.reason));
        Ok(())
    }

    fn results_only(&self) -> BTreeMap<String, StudyResult> {
        self.results
            .iter()
            .map(|(digest, (result, _))| (digest.clone(), *result))
            .collect()
    }

    /// Decide everything that cannot run (budget, failed prerequisites, a blocker the caller
    /// names for a study) and return the next study that can, or `None` when the funnel is done.
    /// `blocker` returns a reason when a ready study must not start (for example no way to apply
    /// its graphics profile); it is recorded as `Blocked`, never run and never dropped.
    pub fn next_runnable(
        &mut self,
        remaining_attempts: u32,
        blocker: &dyn Fn(&ChildStudy) -> Option<&'static str>,
    ) -> anyhow::Result<Option<ChildStudy>> {
        loop {
            let plan = self.plan.clone();
            match next_study(&plan, &self.results_only(), remaining_attempts) {
                NextStudy::Done => return Ok(None),
                NextStudy::DeferBudget(study) => {
                    self.record(study, StudyResult::DeferredBudget, "DeferredBudget")?;
                }
                NextStudy::Blocked(study) => {
                    self.record(study, StudyResult::Blocked, "PredecessorNotQualified")?;
                }
                NextStudy::Run(study) => match blocker(study) {
                    Some(reason) => self.record(study, StudyResult::Blocked, reason)?,
                    None => return Ok(Some(study.clone())),
                },
            }
        }
    }

    /// The plan with no decision recorded (a campaign that has no ledger).
    pub fn undecided(plan: Vec<ChildStudy>) -> Vec<Disposition> {
        plan.into_iter()
            .map(|study| Disposition {
                study_sha256: study.study_sha256,
                profile: study.profile,
                stage: study.stage,
                result: None,
                reason: String::new(),
            })
            .collect()
    }

    /// The least time the mandatory studies still undecided (other than `except`) can take: what an optional study
    /// must leave untouched.
    /// Whether the control for `action` is needed: that action study found nothing to do and no action study qualified.
    pub fn pressure_control_needed(&self, action: super::ResearchAction) -> bool {
        let decided = |study: &ChildStudy| self.results.get(&study.study_sha256);
        let qualified = self.plan.iter().any(|study| {
            matches!(study.stage, Stage::Action(_))
                && matches!(decided(study), Some((StudyResult::Qualified, _)))
        });
        // One qualified control is the campaign's positive control: no second one is owed.
        let controlled = self.plan.iter().any(|study| {
            matches!(study.stage, Stage::PressureControl(_))
                && study.stage != Stage::PressureControl(action)
                && matches!(decided(study), Some((StudyResult::Qualified, _)))
        });
        !qualified
            && !controlled
            && self.plan.iter().any(|study| {
                study.stage == Stage::Action(action)
                    && matches!(decided(study), Some((StudyResult::Unqualified, reason)) if reason == "ActionNotIndicated")
            })
    }

    /// The action study the campaign still needs for its supported-action gate: none once any action study qualified,
    /// otherwise the cheapest undecided one. Further action studies and the feature studies stay optional.
    pub fn required_action(&self, facts: super::driver_attempts::TimeFacts) -> Option<&str> {
        let actions = || {
            self.plan
                .iter()
                .filter(|study| matches!(study.stage, Stage::Action(_)))
        };
        if actions().any(|study| {
            matches!(
                self.results.get(&study.study_sha256),
                Some((StudyResult::Qualified, _))
            )
        }) {
            return None;
        }
        actions()
            .filter(|study| !self.results.contains_key(&study.study_sha256))
            .min_by_key(|study| study.least_seconds(facts))
            .map(|study| study.study_sha256.as_str())
    }

    pub fn undecided_mandatory_floor(
        &self,
        except: &str,
        facts: super::driver_attempts::TimeFacts,
    ) -> u64 {
        self.undecided_mandatory_sum(except, facts, &|study| study.least_seconds(facts))
    }

    /// The fewest attempts the same undecided mandatory studies still have to run.
    pub fn undecided_mandatory_attempts(
        &self,
        except: &str,
        facts: super::driver_attempts::TimeFacts,
    ) -> u64 {
        self.undecided_mandatory_sum(except, facts, &|study| study.least_attempt_count(facts))
    }

    fn undecided_mandatory_sum(
        &self,
        except: &str,
        facts: super::driver_attempts::TimeFacts,
        per: &dyn Fn(&ChildStudy) -> u64,
    ) -> u64 {
        let required = self.required_action(facts);
        // The required action's pressure control is held back with it, before it is known whether it will abstain: found
        // out only afterwards, optional work could already have spent its time.
        let conditional = self.plan.iter().find_map(|study| match study.stage {
            Stage::Action(action) if required == Some(study.study_sha256.as_str()) => Some(action),
            _ => None,
        });
        self.plan
            .iter()
            .filter(|study| {
                (study.is_mandatory()
                    || required == Some(study.study_sha256.as_str())
                    || matches!(study.stage, Stage::PressureControl(action) if conditional == Some(action))
                    || matches!(study.stage, Stage::PressureControl(action) if self.pressure_control_needed(action)))
                    && study.study_sha256 != except
            })
            .filter(|study| !self.results.contains_key(&study.study_sha256))
            .map(per)
            .fold(0u64, u64::saturating_add)
    }

    /// Every planned study in funnel order with its recorded outcome.
    pub fn dispositions(&self) -> Vec<Disposition> {
        self.plan
            .iter()
            .map(|study| {
                let decided = self.results.get(&study.study_sha256);
                Disposition {
                    study_sha256: study.study_sha256.clone(),
                    profile: study.profile,
                    stage: study.stage,
                    result: decided.map(|(result, _)| *result),
                    reason: decided
                        .map(|(_, reason)| reason.clone())
                        .unwrap_or_default(),
                }
            })
            .collect()
    }
}

/// Why a ready study cannot start in this build: its graphics profile cannot be applied to an
/// isolated prefix, and the live action child has no authorization bridge yet. Both are recorded,
/// never silently skipped.
pub fn unexecutable_reason(study: &ChildStudy) -> Option<&'static str> {
    Some(match study.profile {
        Profile::Cpu | Profile::Gpu => "BlockedProfileApplier",
        Profile::Long => "BlockedActionChild",
    })
}

pub(crate) fn open_ledger(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
    create: bool,
) -> anyhow::Result<ChildLedger> {
    use std::os::fd::AsFd;
    if create {
        match crate::syscall::mkdir_private_at(campaign.as_fd(), "child-studies") {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let dir = File::from(crate::syscall::openat_dir_nofollow(
        campaign.as_fd(),
        "child-studies",
    )?);
    let obligations = super::fault_matrix::ObligationPlanV1::for_intent(intent)?;
    let expected = serde_json::to_vec(&obligations)?;
    match crate::syscall::openat_nofollow(dir.as_fd(), FAULT_OBLIGATIONS_FILE) {
        Ok(_) => anyhow::ensure!(
            read_private(&dir, FAULT_OBLIGATIONS_FILE, uid)? == expected,
            "frozen fault obligation ledger differs from admitted campaign"
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => {
            write_new(&dir, FAULT_OBLIGATIONS_FILE, &expected)?;
        }
        Err(error) => return Err(error.into()),
    }
    ChildLedger::open_with_limit(
        dir,
        uid,
        super::child_study::plan(intent)?,
        Some(obligations.scientific_attempt_limit(intent)),
    )
}

/// Open (creating it if needed) the campaign's child-study ledger over its frozen funnel plan.
pub fn open_for_campaign(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<ChildLedger> {
    open_ledger(campaign, uid, intent, true)
}

/// At campaign end: every planned child study that the flat schedule did not execute is decided
/// and recorded (restart-safe; already-recorded decisions are kept).
pub fn settle_unexecuted(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<()> {
    let mut ledger = open_ledger(campaign, uid, intent, true)?;
    ledger.next_runnable(intent.max_attempts, &unexecutable_reason)?;
    Ok(())
}

/// Read-only: the rule each qualified pilot froze, by the pilot's study digest (none without a ledger).
pub fn read_rules(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, FrozenConfirmationRule>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.rules),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

/// The per-study counts asserted by the ledger, to be checked against child journals.
pub(crate) fn read_attempt_counts(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, u32>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.attempts),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

/// Read-only: the plan with whatever has been decided. A campaign without a ledger reports every
/// study undecided.
pub fn read_dispositions(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<Vec<Disposition>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.dispositions()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(ChildLedger::undecided(super::child_study::plan(intent)?))
        }
        Err(error) => Err(error),
    }
}

/// Attempts each recorded study consumed (none without a ledger).
pub(super) fn read_attempts(
    campaign: &File,
    uid: u32,
    intent: &super::ResearchIntentV1,
) -> anyhow::Result<BTreeMap<String, u32>> {
    match open_ledger(campaign, uid, intent, false) {
        Ok(ledger) => Ok(ledger.attempts),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound) =>
        {
            Ok(BTreeMap::new())
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
#[path = "child_ledger_tests.rs"]
mod tests;
