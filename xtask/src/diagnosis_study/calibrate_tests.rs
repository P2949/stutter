//! Missing mixed/confounded evidence is not zero: it can never support replacing a threshold.
use serde_json::json;

use super::calibrate::{Row, decide};

fn row(t: f64, tp: u64, fn_: u64) -> Row {
    Row {
        threshold: t,
        tp,
        fp: 0,
        fn_,
        precision: Some(1.0),
        recall: Some(tp as f64 / (tp + fn_) as f64),
        false_high_observation: 0,
        false_high_causal: 0,
    }
}

#[test]
fn a_holdout_with_no_mixed_row_for_a_threshold_cannot_replace_it() {
    let calibration = [row(2.0, 3, 7), row(1.0, 6, 4)];
    let holdout = [row(2.0, 2, 8), row(1.0, 5, 5)];
    let both = json!({"mixed_sweep": [
        {"threshold": 2.0, "mixed_false_high_causal_claims": 0},
        {"threshold": 1.0, "mixed_false_high_causal_claims": 0}]});
    let decision = decide(2.0, &calibration, &holdout, &json!({}), &both);
    assert!(decision.changed && decision.selected == 1.0, "{decision:?}");
    for missing in [
        json!({}),
        json!({"mixed_sweep": []}),
        json!({"mixed_sweep": [
            {"threshold": 2.0, "mixed_case_count": 0, "mixed_false_high_causal_claims": 0},
            {"threshold": 1.0, "mixed_case_count": 0, "mixed_false_high_causal_claims": 0}]}),
        json!({"mixed_sweep": [{"threshold": 2.0, "mixed_false_high_causal_claims": 0}]}),
        json!({"mixed_sweep": [{"threshold": 1.0, "mixed_false_high_causal_claims": 0}]}),
        json!({"mixed_sweep": [
            {"threshold": 2.0, "mixed_false_high_causal_claims": 0},
            {"threshold": 1.0}]}),
    ] {
        let decision = decide(2.0, &calibration, &holdout, &json!({}), &missing);
        assert!(
            !decision.changed && decision.selected == 2.0,
            "{missing}: {decision:?}"
        );
        assert!(
            decision.reasons.iter().any(|r| r.contains("unobserved")),
            "{missing}: {:?}",
            decision.reasons
        );
    }
}
