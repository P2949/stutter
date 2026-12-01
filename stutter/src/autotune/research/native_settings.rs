//! The game's own settings as a study treatment (PLAN CP-FSR-NATIVE, CP-FG-NATIVE): one Proton build measured with the
//! upscaler or frame generation off and on. The operator names the value the "on" side selects; its list index is only
//! ever one observed in a settings file, so a value never seen keeps the study `BlockedProfileMapping`. An attempt is
//! proven by two independent records: its settings file is the digest of its own side, and the game's result reports
//! the feature on or off to match. The study compares two graphics settings of one build, never two Proton builds.

use std::{borrow::Cow, collections::BTreeMap};

use serde::{Deserialize, Serialize};

use super::{
    ResearchFactor, ResearchIntentV1, Treatment,
    child_study::{ChildStudy, Stage},
    functional_probe::Functional,
    profile_applier::{ProfileEdit, ProfileSpec, Setting},
    report::AttemptEvidenceV1,
};

const GROUP: &str = "/graphics/presets";

/// What one native factor's "on" side selects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeValue {
    pub factor: ResearchFactor,
    /// The value text the game writes for that option, for example as seen in a settings file it saved.
    pub value: String,
    /// The upscaler's quality mode on the on side, for example `Balanced`; one mode is one study, so two modes are two
    /// campaigns and are never pooled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<NativeMode>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMode {
    /// `FSR2`, `FSR3` or `FSR4`.
    pub option: String,
    pub value: String,
}

/// The quality options a mode may name.
const MODES: [&str; 3] = ["FSR2", "FSR3", "FSR4"];

fn plain(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b" _.-".contains(&byte))
}

/// The settings option a native factor switches; `None` for a factor that is not a game setting.
pub fn option_of(factor: ResearchFactor) -> Option<(&'static str, &'static str)> {
    match factor {
        ResearchFactor::NativeUpscaler => Some((GROUP, "ResolutionScaling")),
        ResearchFactor::NativeFrameGeneration => Some((GROUP, "FrameGeneration")),
        _ => None,
    }
}

pub fn is_native(factor: ResearchFactor) -> bool {
    option_of(factor).is_some()
}

/// The native factor a study switches, if it is such a study.
pub fn factor_of(study: &ChildStudy) -> Option<ResearchFactor> {
    match study.stage {
        Stage::Feature(factor) if is_native(factor) => Some(factor),
        _ => None,
    }
}

/// Every authorized native factor names exactly one value, and no value is named for anything else.
pub(super) fn validate(factors: &[ResearchFactor], values: &[NativeValue]) -> anyhow::Result<()> {
    for factor in factors.iter().copied().filter(|factor| is_native(*factor)) {
        anyhow::ensure!(
            values.iter().filter(|item| item.factor == factor).count() == 1,
            "a native setting factor needs exactly one value for its on side"
        );
    }
    for item in values {
        anyhow::ensure!(
            is_native(item.factor) && factors.contains(&item.factor),
            "a native value belongs to an authorized native setting factor"
        );
        anyhow::ensure!(
            plain(&item.value) && !item.value.eq_ignore_ascii_case("off"),
            "a native on value is a short plain name other than off"
        );
        anyhow::ensure!(
            item.mode.as_ref().is_none_or(|mode| {
                item.factor == ResearchFactor::NativeUpscaler
                    && MODES.contains(&mode.option.as_str())
                    && plain(&mode.value)
            }),
            "a quality mode belongs to the upscaler and names one of its quality options"
        );
    }
    Ok(())
}

/// The study profile with only this factor's option, and its quality option if a mode is named, changed.
pub(super) fn on_spec(base: &ProfileSpec, item: &NativeValue) -> Option<ProfileSpec> {
    let (group, name) = option_of(item.factor)?;
    let mut changes = vec![(name, item.value.as_str())];
    if let Some(mode) = &item.mode {
        let option = MODES.iter().find(|option| **option == mode.option)?;
        changes.push((option, mode.value.as_str()));
    }
    let mut spec = base.clone();
    for (name, value) in changes {
        spec.edits
            .retain(|edit| !(edit.group == group && edit.name == name));
        spec.edits.push(ProfileEdit {
            group,
            name,
            to: Setting::Choice {
                value: Cow::Owned(value.to_owned()),
                index: None,
            },
        });
    }
    Some(spec)
}

/// The recorded digest an attempt of `treatment` must have run with: a native study records the off then the on file.
pub(super) fn expected_digest(recorded: &[String], treatment: Treatment) -> Option<&str> {
    let [off, on] = recorded else { return None };
    if off == on {
        return None;
    }
    Some(match treatment {
        Treatment::Off => off,
        Treatment::On => on,
    })
}

/// Whether every completed attempt ran with the settings file of its own side, and both sides ran. The game's own
/// report of the feature is judged separately, as the study's function.
pub(super) fn activation(
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    recorded: &[String],
    intent: &ResearchIntentV1,
) -> bool {
    let Ok(Some(treatments)) = super::treatment::treatments_of(intent) else {
        return false;
    };
    let mut ran = Vec::new();
    let all = evidence.values().all(|item| {
        let Some(treatment) = treatments.get(item.slot_index as usize) else {
            return false;
        };
        ran.push(*treatment);
        item.native_completion.as_deref().is_some_and(|native| {
            expected_digest(recorded, *treatment) == Some(native.settings_sha256.as_str())
        })
    });
    all && ran.contains(&Treatment::Off) && ran.contains(&Treatment::On)
}

/// A setting study's activation and function, from its sealed records alone (the live outcome and the offline replay
/// both use this): the per-side settings files, and what the game reported on each side of the schedule. Anything
/// missing is unproven.
pub(super) fn judged(
    factor: ResearchFactor,
    evidence: &BTreeMap<u32, AttemptEvidenceV1>,
    recorded: &[String],
    intent: &ResearchIntentV1,
) -> (Option<bool>, Option<Functional>) {
    let activated = activation(evidence, recorded, intent);
    let functional = super::treatment::treatments_of(intent)
        .ok()
        .flatten()
        .map_or(Functional::Unproven, |treatments| {
            let attempts: Vec<_> = evidence
                .values()
                .filter_map(|item| {
                    let context = item
                        .native_completion
                        .as_deref()
                        .and_then(|native| native.context.as_ref());
                    Some((*treatments.get(item.slot_index as usize)?, context))
                })
                .collect();
            super::functional_probe::probe(factor, &attempts)
        });
    (Some(activated), Some(functional))
}

/// A setting study's own evidence: each side ran its own file, and the game reported the setting accordingly.
pub(super) fn proven(activation: Option<bool>, functional: Option<Functional>) -> bool {
    activation == Some(true) && functional == Some(Functional::GameReportedSelection)
}

#[cfg(test)]
#[path = "native_settings_tests.rs"]
mod tests;
