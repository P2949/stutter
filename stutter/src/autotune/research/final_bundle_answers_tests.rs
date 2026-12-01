use serde_json::json;

use super::*;

const HEADINGS: [&str; 8] = [
    "## (a)",
    "## (b)",
    "## (c)",
    "## (d)",
    "## (e)",
    "## (f)",
    "## (g)",
    "## Not measured",
];

#[test]
fn an_empty_campaign_answers_every_question_with_what_is_absent() {
    let text = section(&json!({}));
    for heading in HEADINGS {
        assert!(text.contains(heading), "{heading}");
    }
    for absent in [
        "No tool is shown",
        "no feature is shown to have activated",
        "no qualified, verified comparison",
        "there is no scored diagnosis",
        "No applied action or recorded abstention",
        "no study has a runnable-latency result",
        "Restoration is NOT established",
    ] {
        assert!(text.contains(absent), "{absent}\n{text}");
    }
}

/// A verified comparison is stated with its interval; an unqualified one is not a result, and an applied action is
/// reported with the transaction and the way the controller ended it.
#[test]
fn only_qualified_comparisons_are_results_and_actions_carry_their_transactions() {
    let response = json!({
        "verdict": { "restoration_verified": true },
        "child_studies": [
            { "study_sha256": "aaaa", "profile": "cpu", "stage": {"stage": "confirm"}, "result": "qualified", "reason": "" },
            { "study_sha256": "bbbb", "profile": "gpu", "stage": {"stage": "confirm"}, "result": "unqualified", "reason": "TooFewPairs" },
            { "study_sha256": "cccc", "profile": "long", "stage": {"stage": "action"}, "result": "qualified", "reason": "" }
        ],
        "child_reports": { "missing": [], "children": [
            { "study": "aaaa", "reconstruction": true, "report": { "arms": [
                { "source": "ge", "pairs": 8, "numeric_verdict": "improved", "mean_effect_percent": 3.5,
                  "ci_low_percent": 1.0, "ci_high_percent": 6.0 } ] } },
            { "study": "bbbb", "reconstruction": true, "report": { "arms": [
                { "source": "em", "pairs": 2, "numeric_verdict": "regressed" } ] } },
            { "study": "cccc", "reconstruction": true,
              "action_receipts": [ { "action": "CpuAffinityProfile", "pid": 42, "transaction": "exp-1",
                                     "controller_ended": "kept", "controller_reason": "improved" } ],
              "action_latency_result": { "decision": "keep", "pairs": 4 } }
        ] }
    });
    let text = section(&response);
    assert!(
        text.contains("ge improved over 8 pairs, mean effect 3.5% (interval 1.0% to 6.0%)"),
        "{text}"
    );
    assert!(!text.contains("em regressed"), "{text}");
    assert!(
        text.contains("transaction exp-1, controller ended it kept (improved)"),
        "{text}"
    );
    assert!(text.contains("decision keep over 4 pairs."), "{text}");
    assert!(text.contains("unqualified, TooFewPairs"), "{text}");
    assert!(text.contains("Restoration is verified"), "{text}");
    assert!(text.contains("decided to keep: 1."), "{text}");
}
