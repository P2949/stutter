//! The measured effect a feature child states in its bundle row.
use serde_json::{Value, json};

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

/// The final report's seven questions, answered beside the summary.
#[path = "final_bundle_answers.rs"]
pub(super) mod answers;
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
        let monitor =
            study.is_some_and(|study| study["stage"].get("stutter_observation").is_some());
        row["feature_evidence"] = if monitor {
            // Off is the monitor stopped, so the comparison beside this row is Stutter's own cost on the game.
            "MonitorRecordedStoppedAndRunningTheEffectIsTheObservationOverhead"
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
}
