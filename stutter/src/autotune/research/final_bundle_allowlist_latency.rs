//! Closed projection for the measured action-latency result.

use super::*;

pub(crate) fn prefix_cohort(value: &Value) -> bool {
    object_fields(value, &["schema", "cohort"], &["arm_caches"])
        && value["schema"] == 1
        && ["cold", "warm"].contains(&value["cohort"].as_str().unwrap_or(""))
        && value.get("arm_caches").is_none_or(|caches| {
            ["empty", "populated", "mixed", "unknown"].contains(&caches.as_str().unwrap_or(""))
        })
}

pub(crate) fn action_latency(value: &Value) -> bool {
    const KEYS: &[&str] = &[
        "objective",
        "pairs",
        "improved",
        "regressed",
        "no_effect",
        "unresolved",
        "inconclusive",
        "invalid",
        "percentile_resolution",
        "p99_change_percent",
        "measured",
        "decision",
    ];
    const COUNTS: &[&str] = &[
        "improved",
        "regressed",
        "no_effect",
        "unresolved",
        "inconclusive",
        "invalid",
    ];
    let Some(measured) = value.get("measured").and_then(Value::as_array) else {
        return false;
    };
    let mut slots = std::collections::BTreeSet::new();
    let outcomes_match = measured.iter().all(|row| {
        object_fields(row, &["off_slot", "on_slot", "outcome", "off", "on"], &[])
            && row["off_slot"].is_u64()
            && row["on_slot"].is_u64()
            && row["off_slot"] != row["on_slot"]
            && slots.insert(row["off_slot"].as_u64().unwrap_or(u64::MAX))
            && slots.insert(row["on_slot"].as_u64().unwrap_or(u64::MAX))
            && COUNTS.contains(&row["outcome"].as_str().unwrap_or(""))
            && tail(&row["off"])
            && tail(&row["on"])
    });
    let counts_match = value["pairs"].as_u64().is_some_and(|pairs| {
        pairs >= crate::autotune::research::action_latency::MIN_PAIRS as u64
            && COUNTS
                .iter()
                .try_fold(0u64, |sum, key| sum.checked_add(value[*key].as_u64()?))
                == Some(pairs)
            && measured.len() as u64 == pairs
            && COUNTS.iter().all(|key| {
                measured.iter().filter(|row| row["outcome"] == *key).count() as u64
                    == value[*key].as_u64().unwrap_or(u64::MAX)
            })
    });
    let pairs = value["pairs"].as_u64().unwrap_or(0);
    let majority = value["improved"].as_u64().unwrap_or(0) > pairs / 2;
    let shown = value["p99_change_percent"]["ci95_low"]
        .as_f64()
        .is_some_and(|low| low >= crate::autotune::objective::DEFAULT_MIN_IMPROVEMENT_PERCENT);
    let keep = majority
        && shown
        && value["regressed"] == 0
        && value["unresolved"] == 0
        && value["inconclusive"] == 0
        && value["invalid"] == 0;
    let revert = value["regressed"].as_u64().unwrap_or(0) > pairs / 2;
    let null = !majority
        && value["regressed"] == 0
        && value["unresolved"] == 0
        && value["inconclusive"] == 0
        && value["invalid"] == 0;
    let decision_matches = match value["decision"].as_str().unwrap_or("") {
        "keep" => keep,
        "revert" => revert,
        "null" => null,
        "inconclusive" => !keep && !revert && !null,
        _ => false,
    };
    object_fields(value, KEYS, &[])
        && value["objective"] == "game_runnable_latency"
        && COUNTS.iter().all(|key| value[*key].is_u64())
        && value["percentile_resolution"] == "histogram_bucket"
        && effect_matches(&value["p99_change_percent"], measured)
        && outcomes_match
        && counts_match
        && decision_matches
}

fn effect_matches(value: &Value, measured: &[Value]) -> bool {
    let changes: Option<Vec<f64>> = measured
        .iter()
        .map(|pair| {
            let off = pair["off"]["p99_ns"].as_u64()? as f64;
            let on = pair["on"]["p99_ns"].as_u64()? as f64;
            (off > 0.0).then(|| 100.0 * (off - on) / off)
        })
        .collect();
    let expected = changes
        .as_deref()
        .and_then(|values| crate::autotune::statistics::paired_interval(values, 0.95))
        .map(|interval| {
            serde_json::json!({
                "mean": interval.mean,
                "ci95_low": interval.low,
                "ci95_high": interval.high
            })
        })
        .unwrap_or(Value::Null);
    value == &expected
}

fn tail(value: &Value) -> bool {
    object_fields(value, &["events", "p95_ns", "p99_ns", "max_ns"], &[])
        && value["events"].is_u64()
        && ["p95_ns", "p99_ns"]
            .iter()
            .all(|key| is_or_null(&value[*key], Value::is_u64))
        && value["max_ns"].is_u64()
        && match (value["p95_ns"].as_u64(), value["p99_ns"].as_u64()) {
            (Some(p95), Some(p99)) => p95 <= p99,
            _ => true,
        }
        && ["p95_ns", "p99_ns"]
            .iter()
            .all(|key| value[*key].as_u64() <= value["max_ns"].as_u64())
}
