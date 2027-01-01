//! The constants a campaign's verdicts depend on that no pilot measures: what is claimed as an effect, how long the
//! host and the load are given to settle, and what a pilot must show. The intent's policy digest covers them, so a
//! campaign is confirmed under the values it was issued with; a build with other values reads as policy drift.
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use super::{action_latency, child_study, driver_attempts, pilot_rule, thermal, thermal_admission};

/// The family-wise error rate of a confirmation without a pilot rule.
pub(crate) const FAMILY_ALPHA: f64 = 0.05;
/// The smallest effect such a confirmation claims as useful.
pub(crate) const MIN_EFFECT_PERCENT: f64 = 2.0;
/// The margin inside which it calls two arms equivalent.
pub(crate) const EQUIVALENCE_MARGIN_PERCENT: f64 = 1.0;
/// A confirmation must resolve at least this many times the pilot's coefficient of variation.
pub(crate) const EFFECT_OVER_CV: u32 = 2;
/// But never claim sensitivity finer than this (1.00 %), whatever the pilot says.
pub(crate) const EFFECT_FLOOR_BP: u32 = 100;
/// A pilot noisier than this (10.00 %) cannot support a confirmation at the planned size.
pub(crate) const MAX_CV_BP: u32 = 1_000;
/// The prefix must have held its registry and the settings file this long before the game is stopped, so the files
/// are complete.
pub(crate) const PREFIX_INIT_SETTLE: Duration = Duration::from_secs(15);
/// How long a pressure study runs before its load, to have a baseline.
pub(crate) const PRESSURE_BASELINE_SECONDS: u64 = 60;
/// The longest the load runs; the intent's own owned-pressure ceiling bounds it further.
pub(crate) const PRESSURE_LOADED_SECONDS: u64 = 240;
/// How long before a load or a long route ends the campaign asks for kept actions to be released, so that the restore
/// falls inside them.
pub(crate) const PRESSURE_SETTLE_LEAD_SECONDS: u64 = 45;

/// The frozen values, in one canonical record.
fn record() -> Value {
    let settle = thermal_admission::SETTLE_BUDGET;
    json!({
        "family_alpha": FAMILY_ALPHA,
        "min_effect_percent": MIN_EFFECT_PERCENT,
        "equivalence_margin_percent": EQUIVALENCE_MARGIN_PERCENT,
        "effect_over_cv": EFFECT_OVER_CV,
        "effect_floor_bp": EFFECT_FLOOR_BP,
        "max_cv_bp": MAX_CV_BP,
        "min_action_pairs": action_latency::MIN_PAIRS,
        "min_pilot_runs": pilot_rule::MIN_PILOT_RUNS,
        "study_attempts": [
            child_study::PILOT_RUNS_PER_ARM,
            child_study::CONFIRM_ATTEMPTS,
            child_study::PREFERRED_CONFIRM_ATTEMPTS,
            child_study::FEATURE_ATTEMPTS,
            child_study::ACTION_ATTEMPTS,
            child_study::PRESSURE_ATTEMPTS,
        ],
        "thermal_max_wait_ms": settle.max_wait.as_millis() as u64,
        "thermal_steady_samples": settle.steady_samples,
        "thermal_steady_spread_mc": settle.steady_spread_mc,
        "thermal_steady_spacing_ms": settle.steady_spacing.as_millis() as u64,
        "thermal_limit_margin_mc": thermal::LIMIT_MARGIN_MC,
        "cpu_ceiling_mc": thermal::CPU_CEILING_MC,
        "gpu_ceiling_mc": thermal::GPU_CEILING_MC,
        "prefix_init_settle_ms": PREFIX_INIT_SETTLE.as_millis() as u64,
        "pressure_baseline_seconds": PRESSURE_BASELINE_SECONDS,
        "pressure_loaded_seconds": PRESSURE_LOADED_SECONDS,
        "pressure_settle_lead_seconds": PRESSURE_SETTLE_LEAD_SECONDS,
        "attempt_settle_window_seconds": driver_attempts::SETTLE_WINDOW_SECONDS,
    })
}

/// The policy digest an intent carries: the daemon policy together with the frozen procedure.
pub(crate) fn policy_identity(
    policy: &impl Serialize,
    accept_no_power_limit_notice: bool,
) -> serde_json::Result<String> {
    let mut frozen = serde_json::to_vec(&(policy, record()))?;
    // The owner's election changes what a window may conclude, so it is part of the campaign. Unelected, the digest
    // is what it was before the election existed.
    if accept_no_power_limit_notice {
        frozen.extend_from_slice(b"accept_no_power_limit_notice");
    }
    Ok(stutter_core::hash::sha256_hex(&frozen))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A change of any frozen value is a change of campaign identity, and has to be made knowingly here too.
    #[test]
    fn the_frozen_procedure_is_exactly_these_values() {
        assert_eq!(
            record(),
            json!({
                "family_alpha": 0.05, "min_effect_percent": 2.0, "equivalence_margin_percent": 1.0,
                "effect_over_cv": 2, "effect_floor_bp": 100, "max_cv_bp": 1000, "min_action_pairs": 3,
                "min_pilot_runs": 3, "study_attempts": [3, 8, 12, 8, 8, 2],
                "thermal_max_wait_ms": 900_000, "thermal_steady_samples": 3,
                "thermal_steady_spread_mc": 1500, "thermal_steady_spacing_ms": 5000,
                "thermal_limit_margin_mc": 5000,
                "cpu_ceiling_mc": thermal::CPU_CEILING_MC, "gpu_ceiling_mc": thermal::GPU_CEILING_MC,
                "prefix_init_settle_ms": 15_000, "pressure_baseline_seconds": 60,
                "pressure_loaded_seconds": 240, "pressure_settle_lead_seconds": 45,
                "attempt_settle_window_seconds": 120,
            })
        );
    }

    #[test]
    fn the_policy_digest_covers_the_policy_and_the_procedure() {
        let policy = json!({ "a": 1 });
        let digest = policy_identity(&policy, false).unwrap();
        assert_eq!(digest, policy_identity(&policy, false).unwrap());
        assert_ne!(digest, policy_identity(&json!({ "a": 2 }), false).unwrap());
        // Electing the proxy after a freeze is another campaign.
        assert_ne!(digest, policy_identity(&policy, true).unwrap());
        assert_ne!(
            digest,
            stutter_core::hash::sha256_hex(&serde_json::to_vec(&policy).unwrap()),
            "the policy alone does not name the procedure"
        );
    }
}
