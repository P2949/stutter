//! Frozen child-study plan (PLAN section 1 nesting and section 6.3 funnel). One authorized
//! campaign is split into homogeneous, immutable child studies, each with its own question,
//! profile and digest, so graphics profiles, benchmark scenes and Stutter modes are never pooled.
//! Stages that do not fit the attempt budget are sealed `DeferredBudget`, never silently dropped
//! or reported as tested.

use serde::{Deserialize, Serialize};

use super::{ResearchAction, ResearchFactor, ResearchIntentV1};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    /// 1920x1080 raster, frame generation off (provisional label; measurement decides).
    Cpu,
    /// 3440x1440 high raster, frame generation off (provisional label).
    Gpu,
    /// Long in-game work unit for the live Stutter action study.
    Long,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum Stage {
    /// Observe-only screen of every eligible tool, no Stutter mutation.
    Screen,
    /// Three runs per viable arm, to measure run-to-run variability. It freezes the
    /// confirmation rule (effect size and equivalence margin) before any confirmation run starts.
    Pilot,
    /// Frozen confirmation of the selected pair under the pilot's rule.
    Confirm,
    /// Held-out validation: the confirmed pair re-measured on fresh, separately seeded runs under the
    /// same frozen rule, so a winner is claimed only when an independent repetition agrees.
    Holdout,
    /// Preregistered matched comparison of CachyOS generic vs v3, its own frozen study.
    MatchedCachyOs,
    /// Normal-controller action study (Supported actions only).
    Action(ResearchAction),
    /// The campaign's owned-pressure control for an action the study before it found nothing to do (PLAN G5): one
    /// untreated attempt and one whose game competes with the campaign's own bounded load while the action is permitted.
    PressureControl(ResearchAction),
    /// One diagnosis case (PLAN P6): the live controller observed under a condition whose truth was frozen first.
    Diagnosis(super::oracle_cases::diagnosis_case::DiagnosisCase),
    /// One fork-local factor at a time.
    Feature(ResearchFactor),
    /// One supervised, non-measuring launch per cold arm so its prefix and settings exist before any
    /// screen applies a profile (PLAN section 6.1). Present only when the intent froze cold arms.
    Init,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ChildStudy {
    pub profile: Profile,
    pub stage: Stage,
    /// Attempts this study needs at minimum; below this it cannot reach a verdict.
    pub min_attempts: u32,
    /// Digests of the studies that must yield valid evidence first; bound into `study_sha256` so
    /// a dependent study cannot be re-pointed at different predecessors.
    pub depends_on: Vec<String>,
    /// Digest binding the parent intent, profile, stage and requirement. Never reused.
    pub study_sha256: String,
}

/// Which Proton arms a study runs across.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StudyArms {
    /// Every eligible tool of the campaign (the screen).
    All,
    /// Every viable screen arm, subject to the campaign's frozen authorization.
    Viable,
    /// Exactly two of them, selected after the screen: the control and one candidate. Confirmation,
    /// feature and action studies compare two conditions, so their attempt counts divide across two
    /// arms whatever the campaign's tool count is.
    Pair,
    /// Exactly the arms the intent froze as cold: one initialization attempt each.
    Listed,
    /// One of them, fixed after the screen (the control), measured with a factor or an action off and
    /// on: a within-source treatment, not a comparison of Proton builds.
    Single,
}

impl Stage {
    /// The action the real controller may apply in this study: an action study's, or the one a pressure control is for.
    pub fn gated_action(self) -> Option<ResearchAction> {
        match self {
            Stage::Action(action) | Stage::PressureControl(action) => Some(action),
            _ => None,
        }
    }
}

impl ChildStudy {
    /// The treatment a within-source study switches off and on (none for any other study).
    pub fn treatment_spec(&self) -> Option<super::TreatmentSpec> {
        match self.stage {
            Stage::Feature(factor) => Some(super::TreatmentSpec::Factor(factor)),
            Stage::Action(action) | Stage::PressureControl(action) => {
                Some(super::TreatmentSpec::Action(action))
            }
            Stage::Diagnosis(case) => Some(super::TreatmentSpec::Case(case)),
            Stage::Init
            | Stage::Screen
            | Stage::Pilot
            | Stage::Confirm
            | Stage::Holdout
            | Stage::MatchedCachyOs => None,
        }
    }

    pub fn arms(&self) -> StudyArms {
        match self.stage {
            Stage::Init => StudyArms::Listed,
            Stage::Screen => StudyArms::All,
            Stage::Pilot => StudyArms::Viable,
            Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs => StudyArms::Pair,
            Stage::Action(_)
            | Stage::PressureControl(_)
            | Stage::Feature(_)
            | Stage::Diagnosis(_) => StudyArms::Single,
        }
    }
}

/// AB/BA confirmation needs at least four independent pairs, so eight attempts. Six pairs are planned instead when the
/// whole funnel, every confirmatory study that size, still fits what the intent leaves for science (PLAN 3.2:
/// generally six when achievable): its attempts with the transient retries spare, and its active time.
pub(super) const PREFERRED_CONFIRM_ATTEMPTS: u32 = 12;
/// The transient retries PLAN 6.3 permits, kept spare before the larger size is chosen.
const RETRY_HEADROOM: u32 = 2;
pub(super) const PILOT_RUNS_PER_ARM: u32 = 3;
pub(super) const CONFIRM_ATTEMPTS: u32 = 8;

pub(super) const FEATURE_ATTEMPTS: u32 = 8;
pub(super) const ACTION_ATTEMPTS: u32 = 8;
/// One block: the untreated attempt and the loaded one.
pub(super) const PRESSURE_ATTEMPTS: u32 = 2;
/// The least owned pressure an intent must authorize per study for a control to be planned.
pub(crate) const MIN_PRESSURE_SECONDS: u32 = 60;

#[path = "child_study_init.rs"]
mod init;

fn study(
    intent_sha256: &str,
    profile: Profile,
    stage: Stage,
    min_attempts: u32,
    depends_on: Vec<String>,
) -> anyhow::Result<ChildStudy> {
    let study_sha256 = stutter_core::hash::sha256_hex(&serde_json::to_vec(&(
        intent_sha256,
        profile,
        stage,
        min_attempts,
        &depends_on,
    ))?);
    Ok(ChildStudy {
        profile,
        stage,
        min_attempts,
        depends_on,
        study_sha256,
    })
}

/// The ordered funnel for one intent: screens, pilots, confirmations, the supported-action study when the
/// intent authorizes an action, then one study per declared factor on the CPU profile.
pub fn plan(intent: &ResearchIntentV1) -> anyhow::Result<Vec<ChildStudy>> {
    let preferred = plan_with(intent, PREFERRED_CONFIRM_ATTEMPTS)?;
    // The fault slots take their attempts and time first: they are not the funnel's to spend.
    let obligations = super::fault_matrix::ObligationPlanV1::for_intent(intent)?;
    let attempts = preferred.iter().fold(RETRY_HEADROOM, |total, study| {
        total.saturating_add(study.min_attempts)
    });
    let seconds =
        estimated_active_seconds(&preferred, intent).saturating_add(TERMINAL_RESERVE_SECONDS);
    if attempts <= obligations.scientific_attempt_limit(intent)
        && seconds <= u64::from(obligations.scientific_active_seconds(intent))
    {
        return Ok(preferred);
    }
    plan_with(intent, CONFIRM_ATTEMPTS)
}

/// The funnel with every confirmatory study (confirmation, its held-out repetition and the matched comparison) at
/// `confirmatory` attempts.
fn plan_with(intent: &ResearchIntentV1, confirmatory: u32) -> anyhow::Result<Vec<ChildStudy>> {
    let digest = intent.digest()?;
    let tools = u32::try_from(intent.tools.len())?;
    anyhow::ensure!(tools >= 2, "a comparison needs at least two eligible tools");
    let mut studies: Vec<ChildStudy> = Vec::new();
    let screen_deps = init::study_before_screens(intent, &digest, &mut studies)?;
    for profile in [Profile::Cpu, Profile::Gpu] {
        studies.push(study(
            &digest,
            profile,
            Stage::Screen,
            tools,
            screen_deps.clone(),
        )?);
    }
    for profile in [Profile::Cpu, Profile::Gpu] {
        let deps = dependency_digests(&studies, profile, Stage::Pilot);
        // A full position rotation per arm: reserve the worst case of every tool being viable, so admission never assumes
        // attempts the pilot will actually consume (the pilot itself runs over the arms the screen kept).
        let reserved = super::pilot_rule::pilot_attempts(tools);
        studies.push(study(&digest, profile, Stage::Pilot, reserved, deps)?);
    }
    for profile in [Profile::Cpu, Profile::Gpu] {
        let deps = dependency_digests(&studies, profile, Stage::Confirm);
        studies.push(study(&digest, profile, Stage::Confirm, confirmatory, deps)?);
    }
    // The held-out repetition of each profile's confirmation, before anything is built on it.
    for profile in [Profile::Cpu, Profile::Gpu] {
        let deps = dependency_digests(&studies, profile, Stage::Holdout);
        studies.push(study(&digest, profile, Stage::Holdout, confirmatory, deps)?);
    }
    // The explicit CA↔C3 matched comparison study (PLAN §3.1).
    if intent
        .tools
        .iter()
        .any(|tool| tool.source == super::ProtonSource::CachyOs)
        && intent
            .tools
            .iter()
            .any(|tool| tool.source == super::ProtonSource::CachyOsV3)
    {
        let deps = dependency_digests(&studies, Profile::Cpu, Stage::MatchedCachyOs);
        studies.push(study(
            &digest,
            Profile::Cpu,
            Stage::MatchedCachyOs,
            confirmatory,
            deps,
        )?);
    }
    // One study per authorized action; which one actually runs is decided from the qualified
    // diagnosis at run time, never by enum order here.
    let mut actions = intent.actions.clone();
    actions.sort_unstable();
    actions.dedup();
    for action in actions {
        let controlled = action;
        let deps = dependency_digests(&studies, Profile::Long, Stage::Action(action));
        studies.push(study(
            &digest,
            Profile::Long,
            Stage::Action(action),
            ACTION_ATTEMPTS,
            deps,
        )?);
        // Its control runs only if that study abstains; planned only where the intent authorizes owned pressure.
        if intent.max_owned_pressure_seconds_per_study >= MIN_PRESSURE_SECONDS {
            let deps =
                dependency_digests(&studies, Profile::Long, Stage::PressureControl(controlled));
            studies.push(study(
                &digest,
                Profile::Long,
                Stage::PressureControl(controlled),
                PRESSURE_ATTEMPTS,
                deps,
            )?);
        }
    }
    diagnosis_studies(&digest, intent, &mut studies)?;
    let mut factors = intent.factors.clone();
    factors.sort_unstable();
    factors.dedup();
    for factor in factors {
        let deps = dependency_digests(&studies, Profile::Cpu, Stage::Feature(factor));
        studies.push(study(
            &digest,
            Profile::Cpu,
            Stage::Feature(factor),
            FEATURE_ATTEMPTS,
            deps,
        )?);
    }
    Ok(studies)
}

/// The diagnosis cases, planned only where the intent asks for them and authorizes the campaign's own load: the GPU case on the GPU
/// profile, the others on the CPU profile, one block each.
fn diagnosis_studies(
    digest: &str,
    intent: &ResearchIntentV1,
    studies: &mut Vec<ChildStudy>,
) -> anyhow::Result<()> {
    use super::oracle_cases::diagnosis_case::{CASES, DiagnosisCase};
    if !intent.diagnosis_cases || intent.max_owned_pressure_seconds_per_study < MIN_PRESSURE_SECONDS
    {
        return Ok(());
    }
    let compile = intent.compile_case.as_ref().map(|_| DiagnosisCase::Compile);
    for case in CASES.into_iter().chain(compile) {
        let profile = if case == DiagnosisCase::GpuSaturated {
            Profile::Gpu
        } else {
            Profile::Cpu
        };
        let stage = Stage::Diagnosis(case);
        let deps = dependency_digests(studies, profile, stage);
        // One block: the untreated attempt and the one with the case's condition.
        studies.push(study(digest, profile, stage, PRESSURE_ATTEMPTS, deps)?);
    }
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub struct Funnel<'a> {
    pub runnable: Vec<&'a ChildStudy>,
    pub deferred_budget: Vec<&'a ChildStudy>,
}

/// The studies that must be admitted (and later yield valid evidence) before `study` may run.
/// Confirmation needs its profile's screen; the action and feature studies need the CPU screen
/// and confirmation. A budget alone never grants a stage whose prerequisites are not admitted.
fn prerequisites(study: &ChildStudy) -> Vec<(Profile, Stage)> {
    requires(study.profile, study.stage)
}

/// Digests of the already-built prerequisite studies, in a fixed order.
fn dependency_digests(studies: &[ChildStudy], profile: Profile, stage: Stage) -> Vec<String> {
    requires(profile, stage)
        .iter()
        .filter_map(|(p, s)| studies.iter().find(|c| c.profile == *p && c.stage == *s))
        .map(|c| c.study_sha256.clone())
        .collect()
}

fn requires(profile: Profile, stage: Stage) -> Vec<(Profile, Stage)> {
    match stage {
        Stage::Init | Stage::Screen => Vec::new(),
        Stage::Pilot => vec![(profile, Stage::Screen)],
        Stage::Confirm => vec![(profile, Stage::Pilot)],
        // The holdout runs under its pilot's rule and only after the confirmation it repeats qualified.
        Stage::Holdout => vec![(profile, Stage::Pilot), (profile, Stage::Confirm)],
        Stage::MatchedCachyOs => vec![(Profile::Cpu, Stage::Pilot)],
        Stage::Action(_) | Stage::PressureControl(_) | Stage::Feature(_) => {
            vec![
                (Profile::Cpu, Stage::Screen),
                (Profile::Cpu, Stage::Confirm),
            ]
        }
        // A case measures one build, so it needs the screen and confirmation of the profile it runs on.
        Stage::Diagnosis(_) => vec![(profile, Stage::Screen), (profile, Stage::Confirm)],
    }
}

/// Dependency-aware admission in funnel order. A study is admitted only if every prerequisite
/// was admitted and it fits the remaining budget; otherwise it is deferred. A cheap later study
/// is therefore never run as an orphan, and order and frozen requirements are never altered.
/// Admission is necessary, not sufficient: the coordinator still requires each predecessor to
/// have produced valid evidence before starting the dependent stage.
pub fn fit_budget(studies: &[ChildStudy], max_attempts: u32) -> Funnel<'_> {
    let mut remaining = max_attempts;
    let mut funnel = Funnel {
        runnable: Vec::new(),
        deferred_budget: Vec::new(),
    };
    for study in studies {
        let prerequisites_admitted = prerequisites(study).iter().all(|(profile, stage)| {
            funnel
                .runnable
                .iter()
                .any(|s| s.profile == *profile && s.stage == *stage)
        });
        if prerequisites_admitted && study.min_attempts <= remaining {
            remaining -= study.min_attempts;
            funnel.runnable.push(study);
        } else {
            funnel.deferred_budget.push(study);
        }
    }
    funnel
}
/// The sealed result of a finished child study, as the coordinator records it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StudyResult {
    /// Valid, qualified evidence: dependents may build on it.
    Qualified,
    /// Ran but its evidence is not qualified (for example unproven provenance or a refused
    /// comparison). Dependents must not run on it.
    Unqualified,
    Failed,
    DeferredBudget,
    /// Never ran because a prerequisite lacked qualified evidence.
    Blocked,
}

/// Why a dependent study may not start yet.
#[derive(Debug, PartialEq, Eq)]
pub enum NotReady {
    /// A prerequisite has no recorded result yet (still pending or never planned).
    PredecessorPending,
    /// A prerequisite finished without qualified evidence; this study can never run.
    PredecessorNotQualified,
}

/// Dependency gate: a study may start only when every prerequisite it is bound to has a recorded
/// qualified result. Admission by budget alone never satisfies this.
pub fn ready_to_start(
    study: &ChildStudy,
    results: &std::collections::BTreeMap<String, StudyResult>,
) -> Result<(), NotReady> {
    let mut pending = false;
    for digest in &study.depends_on {
        match results.get(digest) {
            Some(StudyResult::Qualified) => {}
            Some(_) => return Err(NotReady::PredecessorNotQualified),
            None => pending = true,
        }
    }
    if pending {
        Err(NotReady::PredecessorPending)
    } else {
        Ok(())
    }
}

/// What the coordinator should do next with the ordered study plan.
#[derive(Debug, PartialEq, Eq)]
pub enum NextStudy<'a> {
    /// Start this study now; it is ready and fits the remaining attempt budget.
    Run(&'a ChildStudy),
    /// This study can never run on the remaining budget: record it `DeferredBudget`.
    DeferBudget(&'a ChildStudy),
    /// A prerequisite finished without qualified evidence: record this study `Blocked`.
    Blocked(&'a ChildStudy),
    /// Every study has a recorded result.
    Done,
}

/// Pick the first study in funnel order that has no recorded result. Order is never changed and
/// a cheaper later study never jumps a blocked or deferred earlier one: each decision is
/// recorded and the function is called again. Predecessors always precede dependents in the
/// plan, so a still-pending predecessor cannot be skipped over.
pub fn next_study<'a>(
    studies: &'a [ChildStudy],
    results: &std::collections::BTreeMap<String, StudyResult>,
    remaining_attempts: u32,
) -> NextStudy<'a> {
    let Some(study) = studies
        .iter()
        .find(|study| !results.contains_key(&study.study_sha256))
    else {
        return NextStudy::Done;
    };
    match ready_to_start(study, results) {
        Err(NotReady::PredecessorNotQualified) => NextStudy::Blocked(study),
        // A pending predecessor precedes this study in the plan, so it would have been chosen
        // first; reaching here means the plan lists a dependent before its prerequisite.
        Err(NotReady::PredecessorPending) => NextStudy::Blocked(study),
        Ok(()) if study.min_attempts <= remaining_attempts => NextStudy::Run(study),
        // A pilot reserves the worst case (every tool viable); how many arms it really starts with is known only after
        // its screens, so the executor judges it against its exact balanced schedule instead of deferring it on the reserve.
        // It is deferred here only when not even the two arms every comparison needs could run.
        Ok(())
            if study.stage == Stage::Pilot
                && super::pilot_rule::pilot_attempts(2) <= remaining_attempts =>
        {
            NextStudy::Run(study)
        }
        Ok(()) => NextStudy::DeferBudget(study),
    }
}

#[cfg(test)]
#[path = "child_study_tests.rs"]
mod tests;

/// What the whole funnel costs in active time if every study runs its reserved attempts at the attempt limit its
/// profile uses (a long action attempt is at least twenty minutes), in funnel order.
pub fn estimated_active_seconds(studies: &[ChildStudy], intent: &ResearchIntentV1) -> u64 {
    studies
        .iter()
        .map(|study| {
            let per_attempt = match study.profile {
                Profile::Long => intent
                    .long_attempt_seconds
                    .unwrap_or(intent.max_attempt_seconds),
                _ => intent.max_attempt_seconds,
            };
            u64::from(study.min_attempts).saturating_mul(u64::from(per_attempt))
        })
        .fold(0u64, u64::saturating_add)
}

/// The studies that cannot all fit the campaign's active time, so the plan says so up front instead of reserving
/// attempts it cannot afford in time: the first study in funnel order whose cumulative estimate passes
/// `max_active_seconds`, and every one after it. The runtime still enforces the real clock; this is the offline
/// feasibility statement for an authorization.
pub fn deferred_for_time<'a>(
    studies: &'a [ChildStudy],
    intent: &ResearchIntentV1,
) -> Vec<&'a ChildStudy> {
    let mut spent = 0u64;
    let mut over = false;
    let mut deferred = Vec::new();
    for study in studies {
        let one = estimated_active_seconds(std::slice::from_ref(study), intent);
        if over || spent.saturating_add(one) > u64::from(intent.max_active_seconds) {
            over = true;
            deferred.push(study);
        } else {
            spent += one;
        }
    }
    deferred
}

/// Whether a study can be afforded in the active time left. Only the first answer refuses work: a study whose least
/// possible time already exceeds what is left is decided, not started. `Uncertain` runs (the real clock and the
/// budget stop still enforce the limit) and `Guaranteed` says even the slowest attempts fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeFeasibility {
    Impossible,
    Uncertain,
    Guaranteed,
}

impl ChildStudy {
    /// The fewest attempts the study can end with. A pilot runs three attempts for each arm that survives screening,
    /// and an arm can fail during the pilot, so its least is one arm.
    pub fn least_attempts(&self) -> u32 {
        match self.stage {
            Stage::Pilot => PILOT_RUNS_PER_ARM,
            _ => self.min_attempts,
        }
    }
}

/// Seconds held back for what follows the last study: the final verification, the restoration of anything still
/// applied and the report. An optional study is admitted only while this and the mandatory work still to run fit.
pub(crate) const TERMINAL_RESERVE_SECONDS: u64 = 600;

impl ChildStudy {
    /// Whether the study is part of the campaign's baseline funnel. Action and feature studies are not, though the ledger
    /// reserves one action study for the supported-action gate (`required_action`); the rest are deferred rather than
    /// allowed to take the time the required work still needs.
    pub(crate) fn is_mandatory(&self) -> bool {
        // Diagnosis cases are planned only when the intent asks for them, and the oracle needs every one.
        !matches!(
            self.stage,
            Stage::Action(_) | Stage::PressureControl(_) | Stage::Feature(_)
        )
    }

    /// The fewest attempts the study will run, a pilot counting the arms its screens say it starts with.
    pub(crate) fn least_attempt_count(&self, facts: super::driver_attempts::TimeFacts) -> u64 {
        u64::from(if self.stage == Stage::Pilot {
            super::pilot_rule::pilot_attempts(facts.pilot_arms)
        } else {
            self.least_attempts()
        })
    }

    /// The time to hold back for the study: its attempt floor, and for a pilot the arms its screens say it will start
    /// with. This sizes the reserve only; whether a study is impossible is judged on `least_attempts`.
    pub(crate) fn least_seconds(&self, facts: super::driver_attempts::TimeFacts) -> u64 {
        let least = if self.profile == Profile::Long {
            facts.long_min
        } else {
            facts.short_min
        };
        let attempts = if self.stage == Stage::Pilot {
            super::pilot_rule::pilot_attempts(facts.pilot_arms)
        } else {
            self.least_attempts()
        };
        u64::from(attempts).saturating_mul(least)
    }

    /// The most time the study can take, from its attempt count and the attempt ceiling.
    pub(crate) fn worst_case_seconds(&self, facts: super::driver_attempts::TimeFacts) -> u64 {
        let most = if self.profile == Profile::Long {
            facts.long_max
        } else {
            facts.short_max
        };
        u64::from(self.min_attempts).saturating_mul(most)
    }
}

/// What the campaign has written so far, to hold back evidence bytes the way time is held back: the bytes used, the
/// cap, and what an attempt has cost so far (the campaign's own records, never a guessed size).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ByteFacts {
    pub used: u64,
    pub cap: u64,
    pub per_attempt: u64,
}

/// Whether admitting `study` would use the evidence bytes the undecided mandatory studies still need. Only an optional
/// study is refused: its minimum attempts and the mandatory attempts left are priced at what an attempt has cost so far.
pub(crate) fn would_consume_the_evidence_reserve(
    study: &ChildStudy,
    bytes: Option<ByteFacts>,
    mandatory_attempts: u64,
    required: bool,
) -> bool {
    let Some(bytes) = bytes else { return false };
    !required
        && !study.is_mandatory()
        && u64::from(study.min_attempts)
            .saturating_add(mandatory_attempts)
            .saturating_mul(bytes.per_attempt)
            .saturating_add(bytes.used)
            > bytes.cap
}

/// Whether admitting `study` would consume the time the still-undecided mandatory studies and the terminal work need.
/// Only an optional study is ever refused here: mandatory work, including the one action study the supported-action gate
/// needs (`required`), runs whenever it is not impossible. An optional study's worst case must fit beside the least the
/// mandatory remainder and the terminal reserve need.
pub(crate) fn would_consume_the_mandatory_reserve(
    study: &ChildStudy,
    facts: super::driver_attempts::TimeFacts,
    mandatory_floor: u64,
    required: bool,
) -> bool {
    !required
        && !study.is_mandatory()
        && study
            .worst_case_seconds(facts)
            .saturating_add(mandatory_floor)
            .saturating_add(TERMINAL_RESERVE_SECONDS)
            > facts.remaining
}

pub(crate) fn time_feasibility(
    study: &ChildStudy,
    facts: super::driver_attempts::TimeFacts,
) -> TimeFeasibility {
    let long = study.profile == Profile::Long;
    let (least, most) = if long {
        (facts.long_min, facts.long_max)
    } else {
        (facts.short_min, facts.short_max)
    };
    if u64::from(study.least_attempts()).saturating_mul(least) > facts.remaining {
        TimeFeasibility::Impossible
    } else if u64::from(study.min_attempts).saturating_mul(most) <= facts.remaining {
        TimeFeasibility::Guaranteed
    } else {
        TimeFeasibility::Uncertain
    }
}
