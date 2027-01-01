use serde_json::{Value, json};

use super::*;

/// One child: its study stage and result, replication, runtime match, failures and GE's pairs and verdict.
struct Child {
    stage: &'static str,
    replication: Option<&'static str>,
    matched: bool,
    failures: bool,
    pairs: u64,
    verdict: &'static str,
    verified: bool,
    control: &'static str,
}

const CONFIRM: Child = Child {
    stage: "confirm",
    replication: None,
    ..HOLDOUT
};

const HOLDOUT: Child = Child {
    stage: "holdout",
    replication: Some("reproduced"),
    matched: true,
    failures: false,
    pairs: 3,
    verdict: "improved",
    verified: true,
    control: "valve_stable",
};

fn grid_of(children: &[Child]) -> Vec<Value> {
    let studies: Vec<Value> = children
        .iter()
        .enumerate()
        .map(|(at, child)| {
            json!({ "study_sha256": format!("{at:04}ff"), "profile": "cpu",
                "stage": { "stage": child.stage }, "result": "qualified" })
        })
        .collect();
    let rows: Vec<Value> = children
        .iter()
        .enumerate()
        .map(|(at, child)| {
            json!({ "study": format!("{at:04}"), "reconstruction": true, "raw_files_verified": child.verified,
                "problem": null, "runtime_matched": child.matched, "replication": child.replication,
                "report": { "control": child.control,
                    "failures": if child.failures { json!([{}]) } else { json!([]) },
                    "arms": [{ "source": "ge", "pairs": child.pairs, "numeric_verdict": child.verdict }] } })
        })
        .collect();
    let response = json!({ "verdict": { "restoration_verified": true },
        "child_reports": { "children": rows } });
    let grid = grid(&studies.iter().collect::<Vec<_>>(), &response);
    assert!(is_grid(&grid), "{grid}");
    grid.as_array().unwrap().clone()
}

fn row<'a>(rows: &'a [Value], build: &str, profile: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["build"] == build && row["profile"] == profile)
        .unwrap()
}

#[test]
fn a_replicated_holdout_speaks_for_its_own_builds_and_profile_only() {
    let rows = grid_of(&[CONFIRM, HOLDOUT]);
    let ge = row(&rows, "ge", "cpu");
    assert_eq!(ge["activated"], "Verified");
    assert_eq!(ge["stable"], "Verified");
    assert_eq!(ge["restore"], "Verified");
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
        assert_eq!(other["restore"], "Unknown");
    }
}

#[test]
fn only_a_replicated_holdout_gives_a_verdict() {
    for weak in [
        Child {
            stage: "pilot",
            ..HOLDOUT
        },
        Child {
            stage: "confirm",
            replication: None,
            ..HOLDOUT
        },
        Child {
            stage: "matched_cachy_os",
            ..HOLDOUT
        },
        Child {
            replication: Some("contradicted"),
            ..HOLDOUT
        },
        Child {
            control: "cachy_os",
            ..HOLDOUT
        },
        Child {
            verified: false,
            ..HOLDOUT
        },
    ] {
        assert_eq!(
            row(&grid_of(&[CONFIRM, weak]), "ge", "cpu")["perf_evidence"],
            "Unverified"
        );
    }
    let damaged = Child {
        verified: false,
        ..CONFIRM
    };
    assert_eq!(
        row(&grid_of(&[damaged, HOLDOUT]), "ge", "cpu")["perf_evidence"],
        "Unverified"
    );
    let disagreeing = grid_of(&[
        CONFIRM,
        HOLDOUT,
        Child {
            verdict: "regressed",
            ..HOLDOUT
        },
    ]);
    assert_eq!(
        row(&disagreeing, "ge", "cpu")["perf_evidence"],
        "Unverified"
    );
}

#[test]
fn an_unmatched_runtime_is_unproven_and_any_failure_unsettles_stability() {
    let unmatched = grid_of(&[Child {
        matched: false,
        ..HOLDOUT
    }]);
    assert_eq!(row(&unmatched, "ge", "cpu")["activated"], "Unverified");
    assert_eq!(row(&unmatched, "ge", "cpu")["functional"], "Unverified");
    // The study in which the build never completed still counts against calling it stable.
    let failed = grid_of(&[
        HOLDOUT,
        Child {
            failures: true,
            pairs: 0,
            ..HOLDOUT
        },
    ]);
    assert_eq!(row(&failed, "ge", "cpu")["stable"], "Unknown");
    // So does one that failed before completing anything, which never verifies.
    let reset = Child {
        failures: true,
        pairs: 0,
        verified: false,
        ..HOLDOUT
    };
    assert_eq!(
        row(&grid_of(&[HOLDOUT, reset]), "ge", "cpu")["stable"],
        "Unknown"
    );
}

#[test]
fn a_changed_shape_or_value_is_not_a_grid() {
    let mut grid = grid(&[], &json!({}));
    grid[0]["restore"] = json!("/home/someone");
    assert!(!is_grid(&grid));
    assert!(!is_grid(&json!([])));
}
