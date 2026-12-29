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
        "verdict": { "final_gate_qualified": true, "loaded_runtime_qualified": true, "raw_files_verified": true,
            "restoration_verified": true },
        "child_studies": [
            { "study_sha256": "aaaa", "profile": "cpu", "stage": {"stage": "confirm"}, "result": "qualified", "reason": "" },
            { "study_sha256": "bbbb", "profile": "gpu", "stage": {"stage": "confirm"}, "result": "unqualified", "reason": "TooFewPairs" },
            { "study_sha256": "cccc", "profile": "long", "stage": {"stage": "action"}, "result": "qualified", "reason": "" }
        ],
        "child_reports": { "missing": [], "children": [
            { "study": "aaaa", "reconstruction": true, "raw_files_verified": true, "report": { "arms": [
                { "source": "ge", "pairs": 8, "numeric_verdict": "improved", "mean_effect_percent": 3.5,
                  "ci_low_percent": 1.0, "ci_high_percent": 6.0 } ] } },
            { "study": "bbbb", "reconstruction": true, "raw_files_verified": true, "report": { "arms": [
                { "source": "em", "pairs": 2, "numeric_verdict": "regressed" } ] } },
            { "study": "cccc", "reconstruction": true, "raw_files_verified": true,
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
    assert!(
        text.contains("unqualified, TooFewPairs (no unblock condition"),
        "{text}"
    );
    assert!(text.contains("Restoration is verified"), "{text}");
    assert!(text.contains("decided to keep: 1."), "{text}");
}

/// A scenario is concluded only from a holdout that reproduced its confirmation; planner counts and denials are stated
/// where a study recorded them.
#[test]
fn the_conclusion_stands_on_reproduced_holdouts_and_denials_are_listed() {
    let holdout = |study: &str, replication: &str, verdict: &str| {
        json!({ "study": study, "reconstruction": true, "raw_files_verified": true, "replication": replication,
                "report": { "arms": [ { "source": "ge", "pairs": 8, "numeric_verdict": verdict } ] } })
    };
    let planned = |digest: &str, profile: &str| {
        json!({ "study_sha256": digest, "profile": profile, "stage": {"stage": "holdout"},
                "result": "qualified", "reason": "" })
    };
    let mut denied = holdout("dddd", "contradicted", "improved");
    denied["described"] = json!({ "planner": { "windows": 2, "evaluations": 40, "denied_evaluations": 7,
                                               "affinity_candidates": 3, "cgroup_candidates": 0 } });
    let mut response = json!({
        "verdict": { "final_gate_qualified": true, "loaded_runtime_qualified": true, "raw_files_verified": true,
            "restoration_verified": true },
        "child_studies": [ planned("aaaa", "cpu"), planned("bbbb", "gpu"), planned("dddd", "long") ],
        "child_reports": { "missing": [], "children": [
            holdout("aaaa", "reproduced", "improved"),
            holdout("bbbb", "reproduced_null", "no_useful_effect"),
            denied,
        ] }
    });
    let text = section(&response);
    assert!(
        text.contains("cpu holdout (aaaa): best source-qualified configuration: ge"),
        "{text}"
    );
    assert!(
        text.contains("gpu holdout (bbbb): no useful difference"),
        "{text}"
    );
    assert!(!text.contains("long holdout (dddd): best"), "{text}");
    assert!(text.contains("evaluated 40 times over 2 windows"), "{text}");
    assert!(text.contains("denied 7 times"), "{text}");
    // The same holdouts inside a campaign that did not pass claim nothing, and unverified raw files count no pairs.
    response["verdict"]["final_gate_qualified"] = false.into();
    for child in response["child_reports"]["children"]
        .as_array_mut()
        .unwrap()
    {
        child["raw_files_verified"] = false.into();
    }
    let partial = section(&response);
    assert!(
        partial.contains("so no configuration is claimed")
            && !partial.contains("best source-qualified")
            && partial.contains("No tool is shown by a verified child report"),
        "{partial}"
    );
}

/// With frame generation the rate counts generated frames: stated as presented, never as a verdict, a valid FPS result
/// or a rank.
#[test]
fn a_frame_generation_study_states_a_presented_rate_and_no_performance_verdict() {
    for factor in ["frame_generation", "native_frame_generation"] {
        let mut stage = json!({"stage": "feature"});
        stage[factor] = serde_json::Value::Null;
        let response = json!({
            "child_studies": [{ "study_sha256": "f1", "profile": "cpu", "stage": stage, "result": "qualified" }],
            "child_reports": { "children": [
                { "study": "f1", "problem": null, "reconstruction": true, "raw_files_verified": true, "report": { "arms": [{
                    "source": "em", "status": "qualified", "numeric_verdict": "improved", "pairs": 4,
                    "mean_effect_percent": 90.0, "ci_low_percent": 80.0, "ci_high_percent": 99.0 }] } },
            ] },
        });
        let rows = super::super::super::child_rows(&response, false);
        assert_eq!(
            rows[0]["frame_population"], "PresentedFramesIncludeGeneratedOnes",
            "{factor}"
        );
        assert_eq!(
            rows[0]["feature_effect"]["numeric_verdict"],
            serde_json::Value::Null
        );
        assert_eq!(
            rows[0]["feature_effect"]["presented_rate_change_percent"],
            90.0
        );
        assert!(
            rows[0]["feature_effect"]
                .get("mean_effect_percent")
                .is_none()
        );
        let answers = section(&response);
        let (_, section) = answers
            .split_once("## (b)")
            .expect("the comparisons section");
        let section = section.split("## (c)").next().unwrap();
        assert!(
            section.contains("- None: no qualified, verified comparison"),
            "{section}"
        );
        assert!(
            section.contains("presented frame rate changed 90.0%"),
            "{section}"
        );
        assert!(
            !section.contains("improved") && !section.contains("ranking by effect"),
            "{section}"
        );
    }
}

#[test]
fn a_feature_row_states_configured_activated_functional_and_measured_apart() {
    let study = |result: &str, reason: &str, factor: &str| {
        let mut stage = serde_json::json!({"stage": "feature"});
        stage[factor] = serde_json::Value::Null;
        serde_json::json!({
            "child_studies": [{ "study_sha256": "f1", "profile": "cpu", "stage": stage,
                "result": result, "reason": reason }],
            "child_reports": { "children": [{ "study": "f1", "problem": null }] },
        })
    };
    let states =
        |response| super::super::super::child_rows(&response, false)[0]["feature_states"].clone();
    let selected = states(study("qualified", "", "native_upscaler"));
    assert_eq!(selected["functional"], "GameReportedSelectionOnly");
    assert_eq!(selected["measured"], false);
    assert_eq!(
        states(study("qualified", "", "nt_sync"))["functional"],
        "BackendWitnessedOnly"
    );
    let unproven = states(study("unqualified", "FeatureActivationUnproven", "nt_sync"));
    assert_eq!(unproven["activated"], false);
    let blocked = states(study("blocked", "BlockedProfileMapping", "native_upscaler"));
    assert_eq!(blocked["configured"], false);
    assert!(blocked["activated"].is_null());
}

/// Any one failed campaign-level gate withdraws every claim, even with a reproduced holdout and verified raw files.
#[test]
fn each_campaign_gate_alone_withdraws_the_best_configuration_claim() {
    let response = |field: Option<&str>, result: &str| {
        let mut response = json!({
            "verdict": { "final_gate_qualified": true, "loaded_runtime_qualified": true,
                "raw_files_verified": true, "restoration_verified": true },
            "child_studies": [ { "study_sha256": "aaaa", "profile": "cpu", "stage": {"stage": "holdout"},
                "result": result, "reason": "" } ],
            "child_reports": { "missing": [], "children": [ { "study": "aaaa", "reconstruction": true,
                "raw_files_verified": true, "replication": "reproduced",
                "report": { "arms": [ { "source": "ge", "pairs": 8, "numeric_verdict": "improved" } ] } } ] }
        });
        if let Some(field) = field {
            response["verdict"][field] = false.into();
        }
        section(&response)
    };
    let whole = response(None, "qualified");
    assert!(
        whole.contains("cpu holdout (aaaa): best source-qualified configuration: ge"),
        "{whole}"
    );
    for field in [
        "final_gate_qualified",
        "loaded_runtime_qualified",
        "raw_files_verified",
        "restoration_verified",
    ] {
        let text = response(Some(field), "qualified");
        assert!(
            text.contains("so no configuration is claimed")
                && !text.contains("best source-qualified"),
            "{field}: {text}"
        );
    }
    // A holdout whose own plan entry did not qualify is no result either.
    let blocked = response(None, "blocked");
    assert!(!blocked.contains("best source-qualified"), "{blocked}");
}

#[test]
fn a_child_that_joins_no_planned_study_supports_no_claim() {
    let planned = "aaaaaaaaaaaaaaaa1111";
    let section_for = |name: &str| {
        section(&json!({
            "verdict": { "final_gate_qualified": true, "loaded_runtime_qualified": true,
                "raw_files_verified": true, "restoration_verified": true },
            "child_studies": [ { "study_sha256": planned, "profile": "cpu", "stage": {"stage": "holdout"},
                "result": "qualified", "reason": "" } ],
            "child_reports": { "missing": [], "children": [ { "study": name, "reconstruction": true,
                "raw_files_verified": true, "replication": "reproduced",
                "report": { "arms": [ { "source": "ge", "pairs": 8, "numeric_verdict": "improved" } ] } } ] }
        }))
    };
    let joined = section_for("aaaaaaaaaaaaaaaa");
    assert!(
        joined.contains("best source-qualified configuration: ge"),
        "{joined}"
    );
    // Another study's digest, a prefix too short to name one, and no name at all.
    for name in ["bbbbbbbbbbbbbbbb", "aaaa", ""] {
        let text = section_for(name);
        assert!(!text.contains("best source-qualified"), "{name:?}: {text}");
    }
}

/// A study that qualifies inside a campaign that did not pass names no build, even descriptively.
#[test]
fn a_failed_campaign_names_no_unbeaten_build() {
    let build = |fps: f64| json!({ "mean_fps": { "mean": fps }, "attempts_failed": 0 });
    let mut response = json!({
        "verdict": { "final_gate_qualified": true, "loaded_runtime_qualified": true, "raw_files_verified": true,
            "restoration_verified": true },
        "child_studies": [ { "study_sha256": "aaaa", "profile": "cpu", "stage": { "stage": "confirm" },
            "result": "qualified", "reason": "" } ],
        "child_reports": { "missing": [], "children": [
            { "study": "aaaa", "reconstruction": true, "raw_files_verified": true,
              "described": { "secondary": { "ge": build(90.0), "cachyos": build(80.0) } }, "report": { "arms": [] } },
        ] }
    });
    assert!(section(&response).contains("builds no other build beats"));
    response["verdict"]["final_gate_qualified"] = false.into();
    assert!(!section(&response).contains("builds no other build beats"));
}
