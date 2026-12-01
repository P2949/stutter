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

const AXES: [Axis; 6] = [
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

/// The arms of a verified study by their effect against the control, best first; arms without a number are left out.
pub fn ranking(report: &Value) -> Vec<String> {
    let mut arms: Vec<(f64, String)> = report["arms"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|arm| {
            let mean = arm["mean_effect_percent"].as_f64()?;
            Some((
                mean,
                format!(
                    "{} {mean}% (interval {}% to {}%)",
                    arm["source"].as_str()?,
                    arm["ci_low_percent"],
                    arm["ci_high_percent"],
                ),
            ))
        })
        .collect();
    arms.sort_by(|a, b| b.0.total_cmp(&a.0));
    arms.into_iter().map(|(_, text)| text).collect()
}

/// Both views for one study's row, appended under `label`; `qualified` studies only are ranked.
pub fn describe(out: &mut String, label: &str, row: &Value, qualified: bool) {
    let ranked = ranking(&row["report"]);
    if qualified && ranked.len() >= 2 {
        let _ = writeln!(
            out,
            "- {label}: ranking by effect against the control: {}.",
            ranked.join("; ")
        );
    }
    if let Some((best, axes)) = front(&row["secondary"]) {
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
    }

    #[test]
    fn arms_are_ranked_by_effect_and_only_qualified_studies_are() {
        let row = json!({ "report": { "arms": [
            { "source": "em", "mean_effect_percent": -1.0, "ci_low_percent": -2.0, "ci_high_percent": 0.0 },
            { "source": "ge", "mean_effect_percent": 3.0, "ci_low_percent": 1.0, "ci_high_percent": 5.0 },
            { "source": "cachy_os", "mean_effect_percent": null } ] } });
        assert!(ranking(&row["report"])[0].starts_with("ge 3"));
        assert_eq!(ranking(&row["report"]).len(), 2);
        let mut out = String::new();
        describe(&mut out, "cpu confirm", &row, false);
        assert!(out.is_empty());
        describe(&mut out, "cpu confirm", &row, true);
        assert!(out.contains("ranking by effect"), "{out}");
    }
}
