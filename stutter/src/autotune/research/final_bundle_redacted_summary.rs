//! Bounded projections for diagnostic material included in the private verification response.

use serde_json::{Value, json};

pub(super) fn raw_native_files(raw: Option<&Value>) -> Value {
    let Some(raw) = raw.filter(|value| !value.is_null()) else {
        return Value::Null;
    };
    let status = raw.get("status").and_then(Value::as_str).unwrap_or("");
    if status == "error" {
        return json!({ "status": "error", "reason": "EvidenceUnavailable" });
    }
    let Some(detail) = raw.get("detail") else {
        return Value::Null;
    };
    let problems = raw
        .pointer("/detail/problems")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .map(|row| {
                    json!({
                        "slot_index": row.get("slot_index"),
                        "reason": "EvidenceUnavailable",
                    })
                })
                .collect::<Vec<_>>()
        })
        .map(Value::Array)
        .unwrap_or(Value::Null);
    json!({
        "status": status,
        "detail": {
            "completed": detail.get("completed"),
            "verified": detail.get("verified"),
            "failed_attempts": detail.get("failed_attempts"),
            "problems": problems,
        },
    })
}
