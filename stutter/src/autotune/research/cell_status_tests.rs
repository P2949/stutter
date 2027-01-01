use serde_json::{Value, json};

use super::*;

fn response(runtime_matched: bool, reconstruction: bool, failures: Value) -> Value {
    json!({
        "verdict": { "restoration_verified": true },
        "child_reports": { "children": [{
            "study": "abc", "reconstruction": reconstruction, "raw_files_verified": true, "problem": null,
            "runtime_matched": runtime_matched,
            "report": { "control": "valve_stable", "failures": failures,
                "arms": [{ "source": "ge", "pairs": 3, "numeric_verdict": "improved" }] },
        }] },
    })
}

fn rows(response: &Value, result: &str) -> Vec<Value> {
    let study = json!({ "study_sha256": "abcdef", "profile": "cpu", "result": result });
    let grid = grid(&[&study], response);
    assert!(is_grid(&grid), "{grid}");
    grid.as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [Value], build: &str, profile: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["build"] == build && row["profile"] == profile)
        .unwrap()
}

#[test]
fn a_verified_child_speaks_for_its_own_builds_and_profile_only() {
    let rows = rows(&response(true, true, json!([])), "qualified");
    let ge = row(&rows, "ge", "cpu");
    assert_eq!(ge["activated"], "Verified");
    assert_eq!(ge["stable"], "Verified");
    assert_eq!(ge["perf_evidence"], "Improved");
    assert_eq!(ge["action_effect"], "Inapplicable");
    assert_eq!(
        row(&rows, "valve_stable", "cpu")["perf_evidence"],
        "Inapplicable"
    );
    for other in [row(&rows, "ge", "gpu"), row(&rows, "em", "cpu")] {
        assert_eq!(other["source_available"], "Unknown");
        assert_eq!(other["functional"], "Unverified");
        assert_eq!(other["perf_evidence"], "Unverified");
    }
}

#[test]
fn weak_evidence_establishes_nothing() {
    let unqualified = rows(&response(true, true, json!([])), "unqualified");
    assert_eq!(
        row(&unqualified, "ge", "cpu")["perf_evidence"],
        "Unverified"
    );
    let mismatched = rows(&response(false, true, json!([])), "qualified");
    assert_eq!(row(&mismatched, "ge", "cpu")["activated"], "Invalid");
    assert_eq!(row(&mismatched, "ge", "cpu")["functional"], "Unverified");
    let failed = rows(&response(true, true, json!([{}])), "qualified");
    assert_eq!(row(&failed, "ge", "cpu")["stable"], "Unknown");
    let unverified = rows(&response(true, false, json!([])), "qualified");
    assert_eq!(row(&unverified, "ge", "cpu")["installed"], "Unknown");
}

#[test]
fn a_changed_shape_or_value_is_not_a_grid() {
    let mut grid = grid(&[], &json!({}));
    grid[0]["restore"] = json!("/home/someone");
    assert!(!is_grid(&grid));
    assert!(!is_grid(&json!([])));
}
