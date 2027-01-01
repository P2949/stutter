//! The measured effect a feature child states in its bundle row.
use serde_json::{Value, json};

/// Each (source, factor) cell with its catalog control and witness disposition.
pub(super) fn dispositions() -> Vec<Value> {
    super::super::features::feature_dispositions()
        .into_iter()
        .map(|(source, factor, disposition)| {
            json!({
                "source": format!("{source:?}"),
                "factor": format!("{factor:?}"),
                "disposition": disposition,
            })
        })
        .collect()
}

/// Each source/factor cell with exact catalog values and its runtime witness path.
pub(super) fn controls() -> Vec<Value> {
    use super::super::{
        feature_proof::Backend,
        features::{FactorBlock, MatrixCell},
    };

    let path = |source, factor| match super::super::feature_proof::backend(factor) {
        Some(Backend::Replacement { .. }) => match source {
            super::super::ProtonSource::Em => "EmShippedReplacement",
            super::super::ProtonSource::Ge => "GeDynamicUpgradeHashUnattested",
            super::super::ProtonSource::CachyOs | super::super::ProtonSource::CachyOsV3 => {
                "CachyGameSpecificReplacementUnattested"
            }
            _ => "NoApplicableReplacement",
        },
        Some(Backend::Content { .. }) => "MappedContentHashComparison",
        Some(Backend::Module(_)) => "MappedModuleWitness",
        Some(Backend::Device(_)) => "OpenDeviceWitness",
        Some(Backend::Ancestor(_)) => "AncestorProcessWitness",
        Some(Backend::Modules(_)) => "MappedBackendWitness",
        None => "NoModeledBackendWitness",
    };
    let blocked = |reason| match reason {
        FactorBlock::NotApplicableToSource => "NotApplicableToSource",
        FactorBlock::NoEnvironmentControl => "NoEnvironmentControl",
        FactorBlock::NotAProtonEnvironmentFactor => "NotAProtonEnvironmentFactor",
        FactorBlock::NeedsQualifiedOutput => "NeedsQualifiedOutput",
        FactorBlock::ConflictingEnvironment => "ConflictingEnvironment",
    };
    super::super::features::feature_matrix()
        .into_iter()
        .map(|(source, factor, cell)| match cell {
            MatrixCell::Planned { on_env, off_env } => json!({
                "source": format!("{source:?}"),
                "factor": format!("{factor:?}"),
                "state": "planned",
                "on_values": on_env,
                "off_values": off_env,
                "blocker": null,
                "backend_path": path(source, factor),
            }),
            MatrixCell::Blocked(reason) => json!({
                "source": format!("{source:?}"),
                "factor": format!("{factor:?}"),
                "state": "blocked",
                "on_values": null,
                "off_values": null,
                "blocker": blocked(reason),
                "backend_path": path(source, factor),
            }),
        })
        .collect()
}

/// The measured effect of one qualified feature child: its own off/on comparison over native runs, never the backend
/// witness. A study without a numeric verdict says why (its status) and states no number.
fn feature_effect(child: &Value) -> Value {
    let arm = child.pointer("/report/arms/0");
    let field = |name: &str| {
        arm.and_then(|arm| arm.get(name))
            .cloned()
            .unwrap_or(Value::Null)
    };
    if field("numeric_verdict").is_null() {
        return json!({ "status": field("status"), "pairs": field("pairs"), "numeric_verdict": null });
    }
    json!({
        "status": field("status"),
        "pairs": field("pairs"),
        "numeric_verdict": field("numeric_verdict"),
        "mean_effect_percent": field("mean_effect_percent"),
        "ci_low_percent": field("ci_low_percent"),
        "ci_high_percent": field("ci_high_percent"),
    })
}

/// A frame generation study's frame figures count the generated frames, so its off/on difference is a change in the
/// presented rate and never a performance verdict (PLAN 8.1 group 8): not engine, simulation or input performance.
const PRESENTED: &str = "PresentedFramesIncludeGeneratedOnes";

fn presented_rate(effect: Value) -> Value {
    json!({
        "status": effect["status"],
        "pairs": effect["pairs"],
        "numeric_verdict": null,
        "presented_rate_change_percent": effect["mean_effect_percent"],
        "ci_low_percent": effect["ci_low_percent"],
        "ci_high_percent": effect["ci_high_percent"],
    })
}

/// A feature study's four states apart, from its recorded reason and effect: configured (its two treatments were
/// planned), activated (the treatment reached the game), functional (the feature was shown working; a game-reported
/// selection is only that, not proof of the algorithm or quality mode), measured (a performance comparison exists).
fn states(row: &Value, reason: &str, witness: &str) -> Value {
    let qualified = row["study_result"] == "qualified" && row["problem"].is_null();
    let (activated, functional) = match reason {
        _ if qualified => (Some(true), witness),
        "FeatureActivatedButNotFunctional" => (Some(true), "No"),
        "FeatureNotObservable" | "FeatureFunctionalUnproven" => (Some(true), "Unknown"),
        "FeatureActivationUnproven" => (Some(false), "Unknown"),
        _ => (None, "Unknown"),
    };
    json!({
        "configured": row["study_result"] != "blocked" && row["study_result"] != "deferred_budget",
        "activated": activated,
        "functional": functional,
        "measured": row["feature_effect"]["numeric_verdict"].is_string(),
    })
}

/// Both sides ran the monitor, one with the probe: the comparison is that probe's cost, and no backend is witnessed.
pub(super) const PROBE_EVIDENCE: &str = "MonitorRecordedProbeOffAndOnTheEffectIsThatProbesOverhead";

fn is_observation(study: Option<&&&Value>) -> bool {
    study.is_some_and(|study| study["stage"].get("stutter_observation").is_some())
}

/// The probe factors, by the names a study's stage carries.
pub(super) const PROBE_FACTORS: [&str; 4] = [
    "observe_gpu_sampling",
    "observe_drm_fence",
    "observe_kms_timing",
    "observe_cpu_perf",
];

fn probe_of(study: Option<&&&Value>) -> Option<&'static str> {
    let study = study?;
    PROBE_FACTORS
        .into_iter()
        .find(|name| study["stage"].get(name).is_some())
}

/// What a redacted copy may still name: a closed list, so an unknown local name refuses the copy.
#[path = "final_bundle_allowlist.rs"]
pub(super) mod allowlist;
/// The final report's seven questions, answered beside the summary.
#[path = "final_bundle_answers.rs"]
pub(super) mod answers;

/// Whether the code is one the report has an unblock condition for.
#[cfg(test)]
pub(super) fn is_listed_code(code: &str) -> bool {
    answers::blockers::lookup(code).is_some()
}

/// The listed code a refusal message starts with, if it names one.
pub(super) fn leading_code(message: &str) -> Option<&'static str> {
    answers::blockers::listed(message.split(':').next()?)
}

/// PLAN.md's own name for a failure or blocker code, if the plan has one.
pub(super) fn plan_failure_code(code: &str) -> Option<&'static str> {
    answers::blockers::lookup(code).and_then(|(name, _)| name)
}
#[cfg(test)]
pub(in crate::autotune::research) use answers::ranking_front;
/// The private redacted copy written beside each bundle.
#[path = "final_bundle_export.rs"]
pub(super) mod export;

/// A qualified feature child passed `feature_proof_valid` (backend in use, which is not a measured effect) and states
/// its own comparison beside that note; no other row carries either.
pub(super) fn annotate(row: &mut Value, child: &Value, study: Option<&&&Value>) {
    let generates = study.is_some_and(|study| {
        ["frame_generation", "native_frame_generation"]
            .iter()
            .any(|name| study["stage"].get(name).is_some())
    });
    if generates {
        row["frame_population"] = PRESENTED.into();
    }
    if row["stage"] == "feature" && row["study_result"] == "qualified" && row["problem"].is_null() {
        // A game setting study compares two settings of one build: its proof is the game's report, not a backend, and
        // its effect says nothing about a Proton build.
        let setting = study.is_some_and(|study| {
            ["native_upscaler", "native_frame_generation"]
                .iter()
                .any(|name| study["stage"].get(name).is_some())
        });
        row["feature_evidence"] = if is_observation(study) {
            // Off is the monitor stopped, so the comparison beside this row is Stutter's own cost on the game.
            "MonitorRecordedStoppedAndRunningTheEffectIsTheObservationOverhead"
        } else if probe_of(study).is_some() {
            row["observed_probe"] = probe_of(study).into();
            PROBE_EVIDENCE
        } else if setting {
            "GameReportedSettingInUseNotAMeasuredEffectAndNotAProtonComparison"
        } else {
            "BackendWitnessedInUseNotAMeasuredEffect"
        }
        .into();
        let effect = feature_effect(child);
        row["feature_effect"] = if generates {
            presented_rate(effect)
        } else {
            effect
        };
        if let Some(difference) = child.pointer("/described/mapped_difference") {
            row["mapped_difference"] = difference.clone();
        }
    }
    if row["stage"] == "feature" {
        let selection = study.is_some_and(|study| {
            [
                "native_upscaler",
                "native_frame_generation",
                "fsr4",
                "frame_generation",
            ]
            .iter()
            .any(|name| study["stage"].get(name).is_some())
        });
        let reason = study
            .and_then(|study| study["reason"].as_str())
            .unwrap_or_default()
            .to_owned();
        let witness = if is_observation(study) || probe_of(study).is_some() {
            "MonitorRecordOnly"
        } else if selection {
            "GameReportedSelectionOnly"
        } else {
            "BackendWitnessedOnly"
        };
        row["feature_states"] = states(row, &reason, witness);
    }
    if let Some(work) = child.pointer("/described/outside_work") {
        row["outside_work"] = work.clone();
    }
    if let Some(observation) = child.pointer("/described/observation") {
        row["observation"] = observation.clone();
    }
    if let Some(planner) = child.pointer("/described/planner") {
        row["planner"] = planner.clone();
    }
    if let Some(secondary) = child.pointer("/described/secondary") {
        row["secondary"] = secondary.clone();
    }
    if let Some(signals) = child.pointer("/described/signals") {
        row["signals"] = signals.clone();
    }
}
