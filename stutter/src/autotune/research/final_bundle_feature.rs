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

/// The final report's seven questions, answered beside the summary.
#[path = "final_bundle_answers.rs"]
pub(super) mod answers;
/// The private redacted copy written beside each bundle.
#[path = "final_bundle_export.rs"]
pub(super) mod export;

/// A qualified feature child passed `feature_proof_valid` (backend in use, which is not a measured effect) and states
/// its own comparison beside that note; no other row carries either.
pub(super) fn annotate(row: &mut Value, child: &Value) {
    if row["stage"] == "feature" && row["study_result"] == "qualified" && row["problem"].is_null() {
        row["feature_evidence"] = "BackendWitnessedInUseNotAMeasuredEffect".into();
        row["feature_effect"] = feature_effect(child);
        if let Some(difference) = child.pointer("/described/mapped_difference") {
            row["mapped_difference"] = difference.clone();
        }
    }
    if let Some(planner) = child.pointer("/described/planner") {
        row["planner"] = planner.clone();
    }
    if let Some(secondary) = child.pointer("/described/secondary") {
        row["secondary"] = secondary.clone();
    }
}
