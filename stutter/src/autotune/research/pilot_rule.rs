//! Pilot-informed confirmation rule (PLAN section 6.3). The effect size a confirmation must be able
//! to resolve and the margin inside which two arms count as equivalent are set from the observed
//! run-to-run variability of a pilot, then frozen with a digest before any confirmation run starts,
//! so thresholds are never tuned after seeing the confirmation data. The rule is expressed in
//! integer basis points (1/100 of a percent): it is embedded in a confirmation study's frozen
//! intent, which must stay exactly comparable, and a float would not be. The constants below are
//! provisional policy (named, tested and digest-bound), not a measured result.

use serde::{Deserialize, Serialize};

use crate::autotune::research::procedure::{EFFECT_FLOOR_BP, EFFECT_OVER_CV, MAX_CV_BP};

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
    /// The digest of the current encoding. A rule with a thermal band is `v2`, which also binds the band's tolerance;
    /// a rule without one has nothing more to bind and keeps the `v1` encoding.
    fn digest(&self) -> String {
        self.digest_encoded(self.thermal_band.is_some(), true)
    }

    fn digest_encoded(&self, with_tolerance: bool, with_conditions: bool) -> String {
        let band = self.thermal_band.map_or_else(String::new, |band| {
            let tolerance = if with_tolerance {
                format!(":tolerance:{}", band.tolerance_mc)
            } else {
                String::new()
            };
            let sensors = match (band.cpu_sensor, band.gpu_sensor) {
                (None, None) => String::new(),
                (cpu, gpu) => format!(":sensors:{cpu:?}:{gpu:?}"),
            };
            // The critical limits the pilot ran under are part of what was frozen (A47-03). A band frozen without them
            // keeps its exact earlier encoding, so legacy digests do not change.
            let limits = match (band.cpu_limit_mc, band.gpu_limit_mc) {
                (None, None) => String::new(),
                (cpu, gpu) => format!(":limits:{cpu:?}:{gpu:?}"),
            };
            // So are the CPU policy and the tuning owners: removing either would turn its check off.
            let conditions = match (band.cpu_policy, band.tuning_owners) {
                _ if !with_conditions => String::new(),
                (None, None) => String::new(),
                (policy, owners) => format!(":conditions:{policy:?}:{owners:?}"),
            };
            format!(
                ":thermal:{}:{}:{}:{}{tolerance}{sensors}{limits}{conditions}",
                band.cpu_low_mc, band.cpu_high_mc, band.gpu_low_mc, band.gpu_high_mc
            )
        });
        let version = if with_tolerance { "v2" } else { "v1" };
        stutter_core::hash::sha256_hex(
            format!(
                "pilot-rule-{version}:{}:{}:{}:{}{}{band}",
                self.pilot_runs,
                self.pilot_cv_bp,
                self.min_effect_bp,
                self.equivalence_margin_bp,
                if self.tail_metric { ":p99" } else { "" }
            )
            .as_bytes(),
        )
    }

    /// The digest matches the current encoding, or an earlier one: a band frozen before its conditions were bound has
    /// no tuning owners, and one frozen before its tolerance was bound can only carry the ceiling tolerance.
    fn digest_matches(&self) -> bool {
        if self.rule_sha256 == self.digest() {
            return self.thermal_band.is_none_or(|band| band.is_derived());
        }
        if self
            .thermal_band
            .is_some_and(|band| band.tuning_owners.is_some())
        {
            return false;
        }
        if self.thermal_band.is_some() && self.rule_sha256 == self.digest_encoded(true, false) {
            return self.thermal_band.is_none_or(|band| band.is_derived());
        }
        self.rule_sha256 == self.digest_encoded(false, false)
            && self.thermal_band.is_none_or(|band| band.is_legacy())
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
            && self.digest_matches()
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
    let cv = variance.sqrt() / mean * 10_000.0;
    // Overflow or a degenerate mean must not become a precise-looking zero through the float-to-integer cast.
    if !mean.is_finite() || !variance.is_finite() || !cv.is_finite() {
        return Err(PilotRefusal::InvalidMeasurement);
    }
    if cv.ceil() > f64::from(MAX_CV_BP) {
        return Err(PilotRefusal::TooNoisy);
    }
    let cv_bp = cv.ceil() as u32;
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

    fn band() -> super::super::thermal::ThermalBand {
        super::super::thermal::ThermalBand {
            cpu_low_mc: 50_000,
            cpu_high_mc: 52_000,
            gpu_low_mc: 40_000,
            gpu_high_mc: 41_000,
            tolerance_mc: 4_000,
            cpu_sensor: None,
            gpu_sensor: None,
            cpu_policy: None,
            tuning_owners: None,
            cpu_limit_mc: None,
            gpu_limit_mc: None,
        }
    }

    fn rule_with(band: super::super::thermal::ThermalBand) -> FrozenConfirmationRule {
        freeze(&[70.0, 73.0, 67.0])
            .unwrap()
            .with_thermal_band(Some(band))
    }

    #[test]
    fn the_thermal_tolerance_is_bound_by_the_digest() {
        let rule = rule_with(band());
        assert!(rule.is_consistent());
        let mut looser = rule.clone();
        looser.thermal_band = Some(super::super::thermal::ThermalBand {
            tolerance_mc: 10_000,
            cpu_sensor: None,
            gpu_sensor: None,
            cpu_policy: None,
            ..band()
        });
        assert!(
            !looser.is_consistent(),
            "a changed tolerance under the old digest"
        );
        let mut redigested = looser.clone();
        redigested.rule_sha256 = redigested.digest();
        assert!(
            !redigested.is_consistent(),
            "a tolerance its spread does not derive"
        );
        assert_ne!(rule.rule_sha256, redigested.rule_sha256);
        let reversed = super::super::thermal::ThermalBand {
            cpu_low_mc: 60_000,
            ..band()
        };
        assert!(!rule_with(reversed).is_consistent());
        let absurd = super::super::thermal::ThermalBand {
            gpu_high_mc: 900_000,
            tolerance_mc: 10_000,
            cpu_sensor: None,
            gpu_sensor: None,
            cpu_policy: None,
            ..band()
        };
        assert!(!rule_with(absurd).is_consistent());
    }

    #[test]
    fn the_critical_limits_are_bound_by_the_digest_and_a_band_without_them_keeps_its_hash() {
        let legacy = rule_with(band());
        let limited = |cpu: Option<i32>, gpu: Option<i32>| {
            rule_with(super::super::thermal::ThermalBand {
                tuning_owners: None,
                cpu_limit_mc: cpu,
                gpu_limit_mc: gpu,
                ..band()
            })
        };
        let rule = limited(Some(95_000), Some(100_000));
        assert!(rule.is_consistent());
        assert_ne!(rule.rule_sha256, legacy.rule_sha256);
        // Editing, dropping or adding a limit while keeping the frozen digest is not a consistent rule.
        for edited in [
            limited(Some(90_000), Some(100_000)),
            limited(None, Some(100_000)),
            limited(None, None),
        ] {
            let mut forged = rule.clone();
            forged.thermal_band = edited.thermal_band;
            assert!(!forged.is_consistent());
            assert_ne!(edited.rule_sha256, rule.rule_sha256);
        }
        let mut stripped = legacy.clone();
        stripped.thermal_band = rule.thermal_band;
        assert!(
            !stripped.is_consistent(),
            "limits cannot be added to a legacy digest"
        );
    }

    #[test]
    fn a_band_frozen_before_the_tolerance_was_bound_stays_legacy() {
        let legacy = super::super::thermal::ThermalBand {
            tolerance_mc: super::super::thermal::MAX_START_SPREAD_MC,
            cpu_sensor: None,
            gpu_sensor: None,
            cpu_policy: None,
            ..band()
        };
        let mut rule = rule_with(legacy);
        rule.rule_sha256 = rule.digest_encoded(false, false);
        assert!(rule.is_consistent());
        assert_ne!(rule.rule_sha256, rule.digest());
        // The legacy digest cannot vouch for a tolerance it never bound.
        let mut forged = rule_with(band());
        forged.rule_sha256 = forged.digest_encoded(false, false);
        assert!(!forged.is_consistent());
    }

    #[test]
    fn a_band_frozen_before_its_conditions_were_bound_still_verifies() {
        let frozen = super::super::thermal::ThermalBand {
            cpu_policy: Some(7),
            tuning_owners: None,
            ..band()
        };
        let mut rule = rule_with(frozen);
        rule.rule_sha256 = rule.digest_encoded(true, false);
        assert_ne!(rule.rule_sha256, rule.digest());
        assert!(rule.is_consistent());
        // Tuning owners were never recorded without being bound, so they cannot ride on the earlier encoding.
        let mut forged = rule_with(super::super::thermal::ThermalBand {
            tuning_owners: Some(9),
            ..frozen
        });
        forged.rule_sha256 = forged.digest_encoded(true, false);
        assert!(!forged.is_consistent());
    }

    #[test]
    fn drifting_any_frozen_band_edge_under_the_old_digest_is_not_a_consistent_rule() {
        let rule = rule_with(band());
        assert!(rule.is_consistent());
        let edges: [fn(&mut super::super::thermal::ThermalBand); 4] = [
            |b| b.cpu_low_mc += 10_000,
            |b| b.cpu_high_mc += 10_000,
            |b| b.gpu_low_mc += 10_000,
            |b| b.gpu_high_mc += 10_000,
        ];
        for drift in edges {
            let mut drifted = rule.clone();
            let mut edited = band();
            drift(&mut edited);
            drifted.thermal_band = Some(edited);
            assert!(
                !drifted.is_consistent(),
                "a band edge drifted 10 C after freezing"
            );
        }
    }

    #[test]
    fn a_pilot_whose_spread_overflows_is_refused_not_zero() {
        assert_eq!(
            freeze(&[f64::MAX, f64::MAX, f64::MAX]),
            Err(PilotRefusal::InvalidMeasurement)
        );
        assert_eq!(
            freeze(&[1e308, 1e-300, 1e308]),
            Err(PilotRefusal::InvalidMeasurement)
        );
        assert!(freeze(&[70.0, 70.0, 70.0]).is_ok());
    }
}
