//! The intent of one child study (PLAN section 1 nesting). A child reuses the normal journalled
//! `Driver` unchanged: it runs on a copy of the campaign's frozen intent whose tools are the study's
//! own arm subset, whose attempt budget is the study's own, and which carries the study's digest,
//! so its schedule, journal, dispatch contexts and report are distinct from its siblings' and from
//! the whole-campaign intent. Nothing else in the frozen intent (identity, policy, window, consent)
//! may differ, and the arms must be tools the campaign already authorized.

use super::{
    ProtonSource, ResearchIntentV1,
    child_study::{ChildStudy, Stage, StudyArms},
    pilot_rule::FrozenConfirmationRule,
};

/// Derive the child's intent over `arms`: every tool of the campaign for a screen, exactly two of
/// its tools for a confirmation, feature or action study. The study's attempts must fill whole
/// blocks across those arms.
pub fn child_intent(
    parent: &ResearchIntentV1,
    study: &ChildStudy,
    arms: &[ProtonSource],
    rule: Option<&FrozenConfirmationRule>,
) -> anyhow::Result<ResearchIntentV1> {
    anyhow::ensure!(
        parent.child_study_sha256.is_none(),
        "a child study cannot be nested in another"
    );
    // The child's tools are the selected arms, in the campaign's own order (whatever order the selector
    // named them in) and with its frozen identities; nothing outside the authorization can be introduced.
    for arm in arms {
        anyhow::ensure!(
            parent.tools.iter().any(|tool| tool.source == *arm),
            "tool for arm {arm:?} not found"
        );
    }
    let tools: Vec<_> = parent
        .tools
        .iter()
        .filter(|tool| arms.contains(&tool.source))
        .cloned()
        .collect();
    let minimum = if matches!(study.arms(), StudyArms::Single | StudyArms::Listed) {
        1
    } else {
        2
    };
    anyhow::ensure!(
        tools.len() == arms.len() && tools.len() >= minimum,
        "the arms are not distinct tools of this campaign"
    );
    match study.arms() {
        StudyArms::Listed => anyhow::ensure!(
            !parent.prefix_init_arms.is_empty()
                && tools.len() == parent.prefix_init_arms.len()
                && tools
                    .iter()
                    .all(|tool| parent.prefix_init_arms.contains(&tool.source)),
            "an initialization study runs exactly the arms the intent froze as cold"
        ),
        StudyArms::All => anyhow::ensure!(
            tools.len() == parent.tools.len(),
            "a screen runs across every authorized tool"
        ),
        StudyArms::Viable => {
            anyhow::ensure!(tools.len() >= 2, "a pilot needs at least two viable tools")
        }
        StudyArms::Pair => {
            anyhow::ensure!(tools.len() == 2, "this study compares exactly two arms")
        }
        StudyArms::Single => anyhow::ensure!(
            tools.len() == 1,
            "a treatment study measures exactly one Proton build"
        ),
    }
    // A feature or action study can only use what the campaign's intent authorized.
    match study.stage {
        Stage::Feature(factor) => anyhow::ensure!(
            parent.factors.contains(&factor),
            "the campaign did not authorize this factor"
        ),
        Stage::Action(action) | Stage::PressureControl(action) => anyhow::ensure!(
            parent.actions.contains(&action),
            "the campaign did not authorize this action"
        ),
        Stage::Init
        | Stage::Diagnosis(_)
        | Stage::Screen
        | Stage::Pilot
        | Stage::Confirm
        | Stage::Holdout
        | Stage::MatchedCachyOs => {}
    }
    // A confirmation runs under the rule its pilot froze; no other study carries one.
    match (study.stage, rule) {
        (Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs, Some(rule)) => anyhow::ensure!(
            rule.is_consistent(),
            "the confirmation rule is not one a pilot could have frozen"
        ),
        (Stage::Confirm | Stage::Holdout | Stage::MatchedCachyOs, None) => {
            anyhow::bail!("a confirmation needs its pilot's frozen rule")
        }
        (_, Some(rule)) => anyhow::ensure!(
            study.arms() == StudyArms::Single
                && rule.is_consistent()
                && rule.thermal_band.is_none(),
            "only a confirmation or a treatment study carries a frozen rule"
        ),
        (_, None) => {}
    }
    // A treatment study fills its blocks across the two treatments of its one build.
    let count = if study.arms() == StudyArms::Single {
        2
    } else {
        u32::try_from(tools.len())?
    };
    let attempts = if matches!(study.stage, Stage::Pilot) {
        super::pilot_rule::pilot_attempts(count)
    } else {
        study.min_attempts
    };
    anyhow::ensure!(
        attempts > 0 && attempts.is_multiple_of(count),
        "the study's attempts do not fill whole blocks across its arms"
    );
    anyhow::ensure!(
        attempts <= parent.max_attempts,
        "the study needs more attempts than the campaign allows"
    );
    let mut child = parent.clone();
    let obligations = super::fault_matrix::ObligationPlanV1::for_intent(parent)?;
    child.tools = tools;
    child.max_attempt_seconds = attempt_seconds(parent, study);
    child.max_attempts = attempts;
    child.max_active_seconds = obligations.scientific_active_seconds(parent);
    child.max_evidence_bytes = obligations.scientific_evidence_bytes(parent);
    child.child_study_sha256 = Some(study.study_sha256.clone());
    child.confirmation_rule = rule.cloned();
    child.treatment = study.treatment_spec();
    child.initialization = study.stage == Stage::Init;
    // The compile runs beside an action study only: a study that never runs it does not name it, so that its record's
    // absence is not read as a compile that went missing.
    if !matches!(study.stage, Stage::Action(_)) {
        child.compile_case = None;
    }
    child.validate()?;
    Ok(child)
}

/// The attempt time limit a child study runs under: the campaign's short benchmark limit for every
/// study, except that a long-profile study runs under the separately authorized long window. With no
/// window authorized it keeps the short limit, and `long_unit_blocker` records such a study blocked
/// before it can start, so a long session is never run under a limit that would cut it short.
pub fn attempt_seconds(parent: &ResearchIntentV1, study: &ChildStudy) -> u32 {
    if study.profile == super::child_study::Profile::Long {
        parent
            .long_attempt_seconds
            .unwrap_or(parent.max_attempt_seconds)
    } else {
        parent.max_attempt_seconds
    }
}

#[cfg(test)]
#[path = "child_intent_tests.rs"]
mod tests;
