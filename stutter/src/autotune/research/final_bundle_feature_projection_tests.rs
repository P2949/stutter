use super::*;

/// A qualified feature child says its backend was witnessed in use; nothing else does, and none claims an effect.
#[test]
fn only_a_qualified_feature_child_without_a_problem_carries_the_backend_in_use_note() {
    let response = json!({
        "child_studies": [
            { "study_sha256": "f1".repeat(32), "profile": "gpu", "stage": {"stage": "feature"}, "result": "qualified" },
            { "study_sha256": "f2".repeat(32), "profile": "gpu", "stage": {"stage": "feature"}, "result": "unqualified" },
            { "study_sha256": "a1".repeat(32), "profile": "long", "stage": {"stage": "action"}, "result": "qualified" },
        ],
        "child_reports": { "children": [
            { "study": "f1f1f1f1f1f1f1f1", "raw_files_verified": true, "problem": null },
            { "study": "f2f2f2f2f2f2f2f2", "raw_files_verified": true, "problem": null },
            { "study": "a1a1a1a1a1a1a1a1", "raw_files_verified": true, "problem": null },
        ] },
    });
    let notes: Vec<Option<String>> = child_rows(&response, false)
        .iter()
        .map(|row| row["feature_evidence"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        notes,
        [
            Some("BackendWitnessedInUseNotAMeasuredEffect".to_owned()),
            None,
            None
        ]
    );
}

#[test]
fn a_qualified_feature_child_states_its_own_measured_effect_or_why_it_has_none() {
    let study = |id: &str, result: &str| json!({ "study_sha256": id.repeat(32), "profile": "gpu", "stage": {"stage": "feature"}, "result": result });
    let response = json!({
        "child_studies": [study("f1", "qualified"), study("f2", "qualified"), study("f3", "unqualified")],
        "child_reports": { "children": [
            { "study": "f1f1f1f1f1f1f1f1", "raw_files_verified": true, "problem": null, "report": { "arms": [{
                "status": "qualified", "numeric_verdict": "improved", "pairs": 8,
                "mean_effect_percent": 3.5, "ci_low_percent": 1.0, "ci_high_percent": 6.0 }] } },
            { "study": "f2f2f2f2f2f2f2f2", "raw_files_verified": true, "problem": null, "report": { "arms": [{
                "status": "refused_TooFewPairs", "pairs": 2, "mean_effect_percent": 9.0 }] } },
            { "study": "f3f3f3f3f3f3f3f3", "raw_files_verified": true, "problem": null, "report": { "arms": [{ "numeric_verdict": "improved" }] } },
        ] },
    });
    let rows = child_rows(&response, false);
    assert_eq!(rows[0]["feature_effect"]["numeric_verdict"], "improved");
    assert_eq!(rows[0]["feature_effect"]["mean_effect_percent"], 3.5);
    assert_eq!(rows[0]["feature_effect"]["pairs"], 8);
    assert_eq!(
        rows[1]["feature_effect"],
        json!({ "status": "refused_TooFewPairs", "pairs": 2, "numeric_verdict": null })
    );
    assert!(rows[2].get("feature_effect").is_none());
    assert!(rows[0].get("frame_population").is_none());
}
