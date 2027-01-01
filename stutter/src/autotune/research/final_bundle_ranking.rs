//! The ranking within one study and the multiobjective view PLAN 6.2 asks for at report time. Both describe what a
//! single scenario's sealed records show: nothing is pooled across scenarios and no global best is named.

use std::fmt::Write;

use serde_json::Value;

/// One axis of the multiobjective view: its name, how a build's figures give it, and whether more is better.
type Axis = (&'static str, fn(&Value) -> Option<f64>, bool);

fn rate(figures: &Value, count: &str, of: &str) -> Option<f64> {
    let total = figures[of].as_f64().filter(|total| *total > 0.0)?;
    Some(figures[count].as_f64()? / total)
}

const AXES: [Axis; 10] = [
    (
        "FPS variation across runs",
        |f| f["fps_variation_percent"].as_f64(),
        false,
    ),
    (
        "FPS per GPU watt",
        |f| {
            let watts = f["gpu_watts"]["mean"]
                .as_f64()
                .filter(|watts| *watts > 0.0)?;
            Some(f["mean_fps"]["mean"].as_f64()? / watts)
        },
        true,
    ),
    (
        "CPU busy outside the game",
        |f| f["outside_cpu_percent"]["mean"].as_f64(),
        false,
    ),
    (
        "other foreground work's runnable delay",
        |f| f["foreground_p99_ms"]["mean"].as_f64(),
        false,
    ),
    ("mean FPS", |f| f["mean_fps"]["mean"].as_f64(), true),
    (
        "1%-low FPS",
        |f| f["one_percent_low_fps"]["mean"].as_f64(),
        true,
    ),
    (
        "99th-percentile frame time",
        |f| f["game_p99_frame_ms"]["mean"].as_f64(),
        false,
    ),
    (
        "failed attempts",
        |f| rate(f, "attempts_failed", "attempts_sealed"),
        false,
    ),
    (
        "thermal-degraded windows",
        |f| rate(f, "thermal_degraded_windows", "observed_windows"),
        false,
    ),
    (
        "power-limited windows",
        |f| rate(f, "gpu_power_limited_windows", "observed_windows"),
        false,
    ),
];

/// The builds no other build beats: one beats another when it is at least as good on every axis every build has, and
/// better on one. Returns the front and the axes used; `None` with fewer than two builds or no shared axis.
pub fn front(secondary: &Value) -> Option<(Vec<String>, Vec<&'static str>)> {
    let builds = secondary.as_object().filter(|builds| builds.len() >= 2)?;
    let axes: Vec<&Axis> = AXES
        .iter()
        .filter(|axis| builds.values().all(|figures| (axis.1)(figures).is_some()))
        .collect();
    if axes.is_empty() {
        return None;
    }
    // Every value turned so that more is better.
    let scored: Vec<(&String, Vec<f64>)> = builds
        .iter()
        .map(|(name, figures)| {
            let values = axes
                .iter()
                .filter_map(|axis| (axis.1)(figures).map(|v| if axis.2 { v } else { -v }))
                .collect();
            (name, values)
        })
        .collect();
    let beats = |a: &[f64], b: &[f64]| {
        a.iter().zip(b).all(|(a, b)| a >= b) && a.iter().zip(b).any(|(a, b)| a > b)
    };
    let front = scored
        .iter()
        .filter(|(_, mine)| !scored.iter().any(|(_, other)| beats(other, mine)))
        .map(|(name, _)| (*name).clone())
        .collect();
    Some((front, axes.iter().map(|axis| axis.0).collect()))
}

/// The arms of a verified study by their point effect against the control, best first, and whether that order is
/// proven: each arm's interval lies wholly above the next one's. Arms without a number are left out.
pub fn ranking(report: &Value) -> (Vec<String>, bool) {
    let mut arms: Vec<(f64, &Value, String)> = report["arms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|arm| {
            let mean = arm["mean_effect_percent"].as_f64()?;
            let text = format!(
                "{} {mean}% (interval {}% to {}%)",
                arm["source"].as_str()?,
                arm["ci_low_percent"],
                arm["ci_high_percent"],
            );
            Some((mean, arm, text))
        })
        .collect();
    arms.sort_by(|a, b| b.0.total_cmp(&a.0));
    let equivalent = |arm: &Value| arm["numeric_verdict"].as_str() == Some("equivalent");
    let separated = arms.windows(2).all(|pair| {
        let (above, below) = (pair[0].1, pair[1].1);
        // Two arms both equivalent to the control differ by less than anything the study set out to resolve.
        !(equivalent(above) && equivalent(below))
            && matches!(
                (above["ci_low_percent"].as_f64(), below["ci_high_percent"].as_f64()),
                (Some(low), Some(high)) if low > high
            )
    });
    (arms.into_iter().map(|(.., text)| text).collect(), separated)
}

/// Both views for one study's row, appended under `label`; `qualified` studies only are ranked.
pub fn describe(out: &mut String, label: &str, row: &Value, qualified: bool) {
    let (ranked, separated) = ranking(&row["report"]);
    if qualified && ranked.len() >= 2 {
        let heading = if separated {
            "ranking by effect against the control"
        } else {
            "effects against the control, not separated (no arm is a proven winner)"
        };
        let _ = writeln!(out, "- {label}: {heading}: {}.", ranked.join("; "));
    }
    if qualified && let Some((best, axes)) = front(&row["secondary"]) {
        let _ = writeln!(
            out,
            "- {label}: builds no other build beats on {}: {}.",
            axes.join(", "),
            best.join(", ")
        );
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_build_beaten_on_every_shared_axis_leaves_the_front_and_a_trade_off_keeps_both() {
        let build = |fps: f64, low: f64, failed: u64| {
            json!({ "mean_fps": { "mean": fps }, "one_percent_low_fps": { "mean": low },
                    "attempts_failed": failed, "attempts_sealed": 4 })
        };
        let beaten = json!({ "ge": build(80.0, 60.0, 0), "em": build(70.0, 50.0, 1) });
        let (best, axes) = front(&beaten).unwrap();
        assert_eq!(best, ["ge"]);
        assert_eq!(axes, ["mean FPS", "1%-low FPS", "failed attempts"]);
        let trade = json!({ "ge": build(80.0, 40.0, 0), "em": build(70.0, 50.0, 0) });
        assert_eq!(front(&trade).unwrap().0, ["em", "ge"]);
        // An axis one build lacks is not compared.
        let mut partial = trade.clone();
        partial["em"]["one_percent_low_fps"] = Value::Null;
        assert_eq!(front(&partial).unwrap().0, ["ge"]);
        assert_eq!(front(&json!({ "ge": build(80.0, 40.0, 0) })), None);
        // An unqualified study names no winning build.
        let row = json!({ "secondary": beaten });
        let mut out = String::new();
        describe(&mut out, "cpu confirm", &row, false);
        assert!(out.is_empty(), "{out}");
        describe(&mut out, "cpu confirm", &row, true);
        assert!(out.contains("no other build beats"), "{out}");
    }

    #[test]
    fn arms_are_ranked_by_effect_and_only_qualified_studies_are() {
        let row = json!({ "report": { "arms": [
            { "source": "em", "mean_effect_percent": -1.0, "ci_low_percent": -2.0, "ci_high_percent": 0.0 },
            { "source": "ge", "mean_effect_percent": 3.0, "ci_low_percent": 1.0, "ci_high_percent": 5.0 },
            { "source": "cachy_os", "mean_effect_percent": null } ] } });
        let (ranked, separated) = ranking(&row["report"]);
        assert!(ranked[0].starts_with("ge 3"));
        assert_eq!(ranked.len(), 2);
        assert!(separated, "1..5 lies wholly above -2..0");
        let mut overlapping = row.clone();
        overlapping["report"]["arms"][0]["ci_high_percent"] = json!(2.0);
        assert!(!ranking(&overlapping["report"]).1);
        let mut text = String::new();
        describe(&mut text, "cpu confirm", &overlapping, true);
        assert!(text.contains("no arm is a proven winner"), "{text}");
        let mut out = String::new();
        describe(&mut out, "cpu confirm", &row, false);
        assert!(out.is_empty());
        describe(&mut out, "cpu confirm", &row, true);
        assert!(out.contains("ranking by effect"), "{out}");
    }

    #[test]
    fn two_arms_both_equivalent_to_the_control_are_never_a_proven_order() {
        let arm = |source: &str, mean: f64, low: f64, high: f64, verdict: &str| {
            json!({ "source": source, "mean_effect_percent": mean, "ci_low_percent": low,
                "ci_high_percent": high, "numeric_verdict": verdict })
        };
        // Disjoint intervals, yet both inside the equivalence margin: the order means nothing.
        let both = json!({ "arms": [arm("a", 1.0, 0.8, 1.2, "equivalent"),
            arm("b", 0.0, -0.2, 0.2, "equivalent")] });
        assert!(!ranking(&both).1);
        let one = json!({ "arms": [arm("a", 4.0, 3.0, 5.0, "improved"),
            arm("b", 0.0, -0.2, 0.2, "equivalent")] });
        assert!(ranking(&one).1);
    }

    #[test]
    fn one_overlap_anywhere_in_the_order_or_a_missing_interval_leaves_no_proven_winner() {
        let arm = |source: &str, mean: f64, low: serde_json::Value, high: serde_json::Value| {
            json!({ "source": source, "mean_effect_percent": mean, "ci_low_percent": low,
                "ci_high_percent": high, "numeric_verdict": "improved" })
        };
        let clear = json!({ "arms": [arm("a", 9.0, json!(8.0), json!(10.0)),
            arm("b", 5.0, json!(4.0), json!(6.0)), arm("c", 1.0, json!(0.0), json!(2.0))] });
        assert!(ranking(&clear).1);
        // Only the lower pair overlaps.
        let mut lower = clear.clone();
        lower["arms"][2]["ci_high_percent"] = json!(4.5);
        assert!(!ranking(&lower).1);
        // An arm with no interval cannot be shown separated from its neighbour.
        let mut missing = clear.clone();
        missing["arms"][1]["ci_low_percent"] = serde_json::Value::Null;
        assert!(!ranking(&missing).1);
        // A lone arm is not ranked against anything and says nothing.
        let lone = json!({ "report": { "arms": [arm("a", 9.0, json!(8.0), json!(10.0))] } });
        let mut text = String::new();
        describe(&mut text, "cpu confirm", &lone, true);
        assert!(text.is_empty(), "{text}");
    }
}
