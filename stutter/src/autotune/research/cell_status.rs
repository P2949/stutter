//! PLAN.md section 3: the status of each baseline cell (a Proton build under a graphics profile). A positive value
//! needs a verified child study that shows it; anything else says it is not established.

use serde_json::{Map, Value, json};

const BUILDS: [&str; 6] = [
    "valve_stable",
    "valve_experimental",
    "cachy_os",
    "cachy_os_v3",
    "ge",
    "em",
];
const PROFILES: [&str; 2] = ["cpu", "gpu"];
const DIMENSIONS: [&str; 11] = [
    "source_available",
    "installed",
    "activated",
    "functional",
    "stable",
    "perf_evidence",
    "attribution_quality",
    "stutter_decision",
    "action_authorized",
    "action_effect",
    "restore",
];
const VALUES: [&str; 9] = [
    "Verified",
    "Invalid",
    "Unverified",
    "Unknown",
    "Inapplicable",
    "Improved",
    "Regressed",
    "Equivalent",
    "NoUsefulEffect",
];

/// One child study of this cell's profile that names the build: its report and whether it ran under the right Proton.
struct Measured<'a> {
    report: &'a Value,
    runtime_matched: bool,
    qualified: bool,
}

fn measured<'a>(
    studies: &[&Value],
    response: &'a Value,
    build: &str,
    profile: &str,
) -> Vec<Measured<'a>> {
    let children = response["child_reports"]["children"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    children
        .iter()
        .filter(|child| {
            child["reconstruction"] == true
                && child["raw_files_verified"] == true
                && child["problem"].is_null()
        })
        .filter_map(|child| {
            let name = child["study"].as_str()?;
            let study = studies.iter().find(|study| {
                study["study_sha256"]
                    .as_str()
                    .is_some_and(|digest| digest.starts_with(name))
            })?;
            let report = &child["report"];
            // A feature or action study measures a treatment, not the build's baseline.
            let baseline = study["profile"] == profile
                && report["treatment"].is_null()
                && (report["control"] == build || arm(report, build).is_some());
            baseline.then(|| Measured {
                report,
                runtime_matched: child["runtime_matched"] == true,
                qualified: study["result"] == "qualified",
            })
        })
        .collect()
}

fn arm<'a>(report: &'a Value, build: &str) -> Option<&'a Value> {
    report["arms"]
        .as_array()?
        .iter()
        .find(|arm| arm["source"] == build)
}

/// Whether the study completed this build at least once: a candidate with a pair, or the control of any pair.
fn completed(item: &Measured, build: &str) -> bool {
    let paired = |arm: &Value| arm["pairs"].as_u64().is_some_and(|pairs| pairs > 0);
    match arm(item.report, build) {
        Some(candidate) => paired(candidate),
        None => item.report["arms"]
            .as_array()
            .is_some_and(|arms| arms.iter().any(paired)),
    }
}

fn perf_evidence(items: &[Measured], build: &str) -> &'static str {
    // The control is what the others are compared with; it has no verdict of its own.
    if !items.is_empty() && items.iter().all(|item| item.report["control"] == build) {
        return "Inapplicable";
    }
    // Only a qualified study's verdict counts, and the latest planned one stands.
    let verdict = items
        .iter()
        .rev()
        .filter(|item| item.qualified)
        .find_map(|item| arm(item.report, build)?["numeric_verdict"].as_str());
    match verdict {
        Some("improved") => "Improved",
        Some("regressed") => "Regressed",
        Some("equivalent") => "Equivalent",
        Some("no_useful_effect") => "NoUsefulEffect",
        _ => "Unverified",
    }
}

fn cell(studies: &[&Value], response: &Value, build: &str, profile: &str) -> Value {
    let items = measured(studies, response, build, profile);
    let ran: Vec<&Measured> = items.iter().filter(|item| completed(item, build)).collect();
    let present = if items.is_empty() {
        "Unknown"
    } else {
        "Verified"
    };
    let activated = if ran.is_empty() {
        "Unverified"
    } else if ran.iter().all(|item| item.runtime_matched) {
        "Verified"
    } else {
        "Invalid"
    };
    let functional = if activated == "Verified" {
        "Verified"
    } else {
        "Unverified"
    };
    let failed = ran.iter().any(|item| {
        item.report["failures"]
            .as_array()
            .is_some_and(|failures| !failures.is_empty())
    });
    // A failure names a slot, not a build, so a study with any failure says nothing either way.
    let stable = if ran.is_empty() || failed {
        "Unknown"
    } else {
        "Verified"
    };
    let restore = if response["verdict"]["restoration_verified"] == true {
        "Verified"
    } else {
        "Unknown"
    };
    let values = [
        present,
        present,
        activated,
        functional,
        stable,
        perf_evidence(&items, build),
        "Unverified",
        // A baseline cell applies no action.
        "Inapplicable",
        "Inapplicable",
        "Inapplicable",
        restore,
    ];
    let mut row: Map<String, Value> = DIMENSIONS
        .iter()
        .zip(values)
        .map(|(key, value)| ((*key).to_owned(), json!(value)))
        .collect();
    row.insert("build".to_owned(), json!(build));
    row.insert("profile".to_owned(), json!(profile));
    Value::Object(row)
}

pub(crate) fn grid(studies: &[&Value], response: &Value) -> Value {
    let cells: Vec<Value> = BUILDS
        .iter()
        .flat_map(|build| {
            PROFILES
                .iter()
                .map(|profile| cell(studies, response, build, profile))
        })
        .collect();
    json!(cells)
}

/// Whether `value` is the grid's shape: every cell once, in order, with only listed values.
pub(crate) fn is_grid(value: &Value) -> bool {
    let cells = BUILDS
        .iter()
        .flat_map(|build| PROFILES.iter().map(move |profile| (build, profile)));
    value.as_array().is_some_and(|rows| {
        rows.len() == BUILDS.len() * PROFILES.len()
            && rows.iter().zip(cells).all(|(row, (build, profile))| {
                row.as_object().is_some_and(|object| {
                    object.len() == DIMENSIONS.len() + 2
                        && row["build"] == *build
                        && row["profile"] == *profile
                        && DIMENSIONS
                            .iter()
                            .all(|key| VALUES.contains(&row[*key].as_str().unwrap_or("")))
                })
            })
    })
}

#[cfg(test)]
#[path = "cell_status_tests.rs"]
mod tests;
