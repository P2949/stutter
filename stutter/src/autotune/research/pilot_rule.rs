//! Pilot-informed confirmation rule (PLAN section 6.3). The effect size a confirmation must be able
//! to resolve and the margin inside which two arms count as equivalent are set from the observed
//! run-to-run variability of a pilot, then frozen with a digest before any confirmation run starts,
//! so thresholds are never tuned after seeing the confirmation data. The rule is expressed in
//! integer basis points (1/100 of a percent): it is embedded in a confirmation study's frozen
//! intent, which must stay exactly comparable, and a float would not be. The constants below are
//! provisional policy (named, tested and digest-bound), not a measured result.

use serde::{Deserialize, Serialize};

/// Fewer pilot runs per arm cannot estimate a spread.
pub const MIN_PILOT_RUNS: usize = 3;

/// Runs each arm of a pilot over `arms` builds gets: the smallest whole number of position rotations that is at least
/// [`MIN_PILOT_RUNS`], so every build occupies every position of a block equally often and run order is not read as a
/// difference between builds (S-07).
pub const fn pilot_runs_per_arm(arms: usize) -> usize {
    if arms < 2 {
        MIN_PILOT_RUNS
    } else {
        arms * MIN_PILOT_RUNS.div_ceil(arms)
    }
}

/// Whether the builds a pilot ranked all carry the same whole number of runs, at least [`MIN_PILOT_RUNS`].
pub fn complete_rotations(mut runs: impl Iterator<Item = usize>) -> bool {
    runs.next()
        .is_none_or(|first| first >= MIN_PILOT_RUNS && runs.all(|other| other == first))
}

/// Attempts of a whole pilot over `arms` builds.
pub fn pilot_attempts(arms: u32) -> u32 {
    arms.saturating_mul(u32::try_from(pilot_runs_per_arm(arms as usize)).unwrap_or(u32::MAX))
}
/// A confirmation must resolve at least this many times the pilot's coefficient of variation.
const EFFECT_OVER_CV: u32 = 2;
/// But never claim sensitivity finer than this (1.00 %), whatever the pilot says.
const EFFECT_FLOOR_BP: u32 = 100;
/// A pilot noisier than this (10.00 %) cannot support a confirmation at the planned size.
const MAX_CV_BP: u32 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrozenConfirmationRule {
    pub pilot_runs: u32,
    /// The pilot's coefficient of variation, rounded up, in basis points.
    pub pilot_cv_bp: u32,
    pub min_effect_bp: u32,
    pub equivalence_margin_bp: u32,
    /// The pilot ran on the 99th-percentile frame time (as FPS), and so must its confirmation: the metric is
    /// frozen with the rule, before any confirming data. Absent means the average FPS.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tail_metric: bool,
    /// The pilot's start temperatures; the confirmation must start within the same spread of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thermal_band: Option<super::thermal::ThermalBand>,
    /// SHA-256 of the rule's other fields; the confirmation study binds it.
    pub rule_sha256: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PilotRefusal {
    TooFewRuns,
    InvalidMeasurement,
    TooNoisy,
}

impl FrozenConfirmationRule {
    fn digest(&self) -> String {
        let band = self.thermal_band.map_or_else(String::new, |band| {
            format!(
                ":thermal:{}:{}:{}:{}",
                band.cpu_low_mc, band.cpu_high_mc, band.gpu_low_mc, band.gpu_high_mc
            )
        });
        stutter_core::hash::sha256_hex(
            format!(
                "pilot-rule-v1:{}:{}:{}:{}{}{band}",
                self.pilot_runs,
                self.pilot_cv_bp,
                self.min_effect_bp,
                self.equivalence_margin_bp,
                if self.tail_metric { ":p99" } else { "" }
            )
            .as_bytes(),
        )
    }

    /// The same rule with the pilot's thermal band; the digest binds it.
    pub fn with_thermal_band(mut self, band: Option<super::thermal::ThermalBand>) -> Self {
        self.thermal_band = band;
        self.rule_sha256 = self.digest();
        self
    }

    /// The same rule, frozen on the tail metric (or not): the digest binds the choice.
    pub fn with_tail_metric(mut self, tail: bool) -> Self {
        self.tail_metric = tail;
        self.rule_sha256 = self.digest();
        self
    }

    /// The rule is internally consistent: its digest matches and its thresholds follow from its
    /// pilot spread by the frozen policy, so a hand-edited threshold is detected.
    pub fn is_consistent(&self) -> bool {
        let min_effect = self
            .pilot_cv_bp
            .saturating_mul(EFFECT_OVER_CV)
            .max(EFFECT_FLOOR_BP);
        self.pilot_runs as usize >= MIN_PILOT_RUNS
            && self.pilot_cv_bp <= MAX_CV_BP
            && self.min_effect_bp == min_effect
            && self.equivalence_margin_bp == min_effect / 2
            && self.rule_sha256 == self.digest()
    }
}

/// Freeze the confirmation rule from one arm's per-run average FPS (one value per whole run).
pub fn freeze(pilot_fps: &[f64]) -> Result<FrozenConfirmationRule, PilotRefusal> {
    if pilot_fps.len() < MIN_PILOT_RUNS {
        return Err(PilotRefusal::TooFewRuns);
    }
    if pilot_fps.iter().any(|v| !v.is_finite() || *v <= 0.0) {
        return Err(PilotRefusal::InvalidMeasurement);
    }
    let n = pilot_fps.len() as f64;
    let mean = pilot_fps.iter().sum::<f64>() / n;
    let variance = pilot_fps.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / (n - 1.0);
    // Rounded up so the rule is never finer than the pilot supports.
    let cv_bp = (variance.sqrt() / mean * 10_000.0).ceil() as u32;
    if cv_bp > MAX_CV_BP {
        return Err(PilotRefusal::TooNoisy);
    }
    let min_effect = cv_bp.saturating_mul(EFFECT_OVER_CV).max(EFFECT_FLOOR_BP);
    let mut rule = FrozenConfirmationRule {
        pilot_runs: pilot_fps.len() as u32,
        pilot_cv_bp: cv_bp,
        min_effect_bp: min_effect,
        equivalence_margin_bp: min_effect / 2,
        tail_metric: false,
        thermal_band: None,
        rule_sha256: String::new(),
    };
    rule.rule_sha256 = rule.digest();
    Ok(rule)
}

/// The rule a pilot freezes from its runs (one value per whole run, with its arm): each of the two arms
/// needs enough runs, and the rule follows the noisier arm so it is never finer than either supports.
/// The executor and the independent verifier both use this one derivation.
pub fn rule_from_runs(
    runs: &[(super::ProtonSource, f64)],
) -> Result<FrozenConfirmationRule, &'static str> {
    let mut arms: std::collections::BTreeMap<super::ProtonSource, Vec<f64>> =
        std::collections::BTreeMap::new();
    for (arm, fps) in runs {
        arms.entry(*arm).or_default().push(*fps);
    }
    if arms.len() != 2 {
        return Err("PilotArms");
    }
    let mut chosen: Option<FrozenConfirmationRule> = None;
    for runs in arms.values() {
        let rule = freeze(runs).map_err(|refusal| match refusal {
            PilotRefusal::TooFewRuns => "PilotTooThin",
            PilotRefusal::TooNoisy => "PilotTooNoisy",
            PilotRefusal::InvalidMeasurement => "PilotInvalid",
        })?;
        if chosen
            .as_ref()
            .is_none_or(|best| rule.pilot_cv_bp > best.pilot_cv_bp)
        {
            chosen = Some(rule);
        }
    }
    chosen.ok_or("PilotArms")
}

/// A matched study's own rule: its runs' spread, on the metric and in the thermal band its pilot froze.
pub fn matched_rule(
    runs: &[(super::ProtonSource, f64)],
    pilot: Option<&FrozenConfirmationRule>,
) -> Result<FrozenConfirmationRule, &'static str> {
    Ok(rule_from_runs(runs)?
        .with_tail_metric(pilot.is_some_and(|rule| rule.tail_metric))
        .with_thermal_band(pilot.and_then(|rule| rule.thermal_band)))
}

/// Select a pair only after every viable pilot arm has its full rotation of usable whole-run measurements, then
/// freeze the rule from that selected pair. Runtime and independent replay share this derivation.
pub fn rule_from_all_pilots(
    sources: &[super::ProtonSource],
    runs: &[(super::ProtonSource, f64)],
) -> Result<FrozenConfirmationRule, &'static str> {
    let mut grouped = std::collections::BTreeMap::<super::ProtonSource, Vec<f64>>::new();
    for &(arm, fps) in runs {
        if !sources.contains(&arm) {
            return Err("PilotArms");
        }
        grouped.entry(arm).or_default().push(fps);
    }
    if grouped
        .values()
        .any(|runs| runs.iter().any(|fps| !fps.is_finite() || *fps <= 0.0))
    {
        return Err("PilotInvalid");
    }
    let full = pilot_runs_per_arm(sources.len());
    if sources.len() < 2 || grouped.values().any(|runs| runs.len() > full) {
        return Err("PilotTooThin");
    }
    // A build with an incomplete pilot is not ranked. The caller must separately establish that
    // its missing runs were sealed compatibility failures, not health or integrity failures.
    grouped.retain(|_, runs| runs.len() == full);
    let pair =
        super::arm_selection::select_pair_from_sources(sources, &grouped).ok_or("PilotArms")?;
    let selected: Vec<_> = runs
        .iter()
        .copied()
        .filter(|(source, _)| pair.contains(source))
        .collect();
    rule_from_runs(&selected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_arm_pilot_selects_after_three_runs_and_falls_back_if_control_failed() {
        use super::super::ProtonSource::{Em, Ge, ValveStable};
        let sources = [ValveStable, Ge, Em];
        let runs = [
            (ValveStable, 60.0),
            (ValveStable, 61.0),
            (ValveStable, 59.0),
            (Ge, 80.0),
            (Ge, 81.0),
            (Ge, 79.0),
            (Em, 90.0),
            (Em, 91.0),
            (Em, 89.0),
        ];
        let selected: Vec<_> = runs
            .iter()
            .copied()
            .filter(|(source, _)| *source == ValveStable || *source == Em)
            .collect();
        assert_eq!(
            rule_from_all_pilots(&sources, &runs).unwrap(),
            rule_from_runs(&selected).unwrap()
        );
        let fallback: Vec<_> = runs
            .iter()
            .copied()
            .filter(|(source, _)| *source != ValveStable)
            .collect();
        assert!(rule_from_all_pilots(&sources, &fallback).is_ok());
        assert!(rule_from_all_pilots(&sources, &fallback[..3]).is_err());
    }

    #[test]
    fn every_pilot_arm_occupies_every_block_position_equally_often() {
        for arms in 2..=6 {
            let runs = pilot_runs_per_arm(arms);
            assert!(runs >= MIN_PILOT_RUNS && runs.is_multiple_of(arms));
            let slots = super::super::scheduler::balanced(arms, runs, 11).unwrap();
            for arm in 0..arms {
                let counts: Vec<usize> = (0..arms)
                    .map(|position| {
                        slots
                            .iter()
                            .filter(|s| s.arm == arm && s.position == position)
                            .count()
                    })
                    .collect();
                assert!(
                    counts.iter().all(|c| *c == runs / arms),
                    "{arms} arms: {counts:?}"
                );
            }
        }
        // Three blocks of six arms would leave half of each arm's positions unvisited.
        assert_eq!(pilot_runs_per_arm(6), 6);
    }

    #[test]
    fn the_rule_follows_the_pilots_spread_and_is_frozen_by_digest() {
        let calm = freeze(&[70.0, 70.1, 69.9]).unwrap();
        let noisy = freeze(&[70.0, 73.0, 67.0]).unwrap();
        assert!(calm.min_effect_bp >= EFFECT_FLOOR_BP);
        assert!(noisy.min_effect_bp > calm.min_effect_bp);
        assert_eq!(noisy.equivalence_margin_bp, noisy.min_effect_bp / 2);
        assert_eq!(calm, freeze(&[70.0, 70.1, 69.9]).unwrap());
        assert_ne!(calm.rule_sha256, noisy.rule_sha256);
        assert!(calm.is_consistent() && noisy.is_consistent());
    }

    #[test]
    fn a_pilot_that_cannot_support_a_confirmation_is_refused() {
        assert_eq!(freeze(&[70.0, 71.0]), Err(PilotRefusal::TooFewRuns));
        assert_eq!(
            freeze(&[70.0, f64::NAN, 71.0]),
            Err(PilotRefusal::InvalidMeasurement)
        );
        assert_eq!(
            freeze(&[70.0, 0.0, 71.0]),
            Err(PilotRefusal::InvalidMeasurement)
        );
        assert_eq!(freeze(&[40.0, 70.0, 100.0]), Err(PilotRefusal::TooNoisy));
    }

    #[test]
    fn an_edited_or_forged_rule_is_not_consistent() {
        let rule = freeze(&[70.0, 73.0, 67.0]).unwrap();
        let mut looser = rule.clone();
        looser.min_effect_bp *= 3;
        assert!(
            !looser.is_consistent(),
            "a loosened threshold with the old digest"
        );
        let mut redigested = looser.clone();
        redigested.rule_sha256 = redigested.digest();
        assert!(
            !redigested.is_consistent(),
            "thresholds must follow from the pilot spread, not just match their digest"
        );
        let mut thin = rule.clone();
        thin.pilot_runs = 1;
        assert!(!thin.is_consistent());
        let mut wrong_digest = rule;
        wrong_digest.rule_sha256 = "0".repeat(64);
        assert!(!wrong_digest.is_consistent());
    }
}
