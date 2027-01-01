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
const VALUES: [&str; 8] = [
    "Verified",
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
    /// The verdict may be published: a qualified holdout that reproduced its confirmation. A pilot has no
    /// frozen rule, a confirmation alone may be contradicted, and a matched study's control is not Valve's.
    replicated: bool,
    /// A qualified confirmation, which a holdout's replication is measured against.
    confirmation: bool,
    /// Reconstructed, with its native files replayed. Only such a study supports a positive claim; one that
    /// is not still counts its failures, as one that failed before completing anything never verifies.
    verified: bool,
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
                verified: child["reconstruction"] == true
                    && child["raw_files_verified"] == true
                    && child["problem"].is_null(),
                confirmation: study["result"] == "qualified"
                    && study["stage"]["stage"] == "confirm",
                // Without a viable Valve build two forks are compared, and the verdict is not against stock.
                replicated: study["result"] == "qualified"
                    && study["stage"]["stage"] == "holdout"
                    && matches!(
                        report["control"].as_str(),
                        Some("valve_stable" | "valve_experimental")
                    )
                    && matches!(
                        child["replication"].as_str(),
                        Some("reproduced" | "reproduced_null")
                    ),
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
    // A replication of a confirmation that does not itself verify reproduces nothing.
    if !items.iter().any(|item| item.confirmation) {
        return "Unverified";
    }
    // Several replicated holdouts must agree; their order says nothing.
    let mut verdicts = items
        .iter()
        .filter(|item| item.replicated)
        .filter_map(|item| arm(item.report, build)?["numeric_verdict"].as_str());
    let first = verdicts.next();
    let agreed = first.filter(|first| verdicts.all(|other| other == *first));
    match agreed {
        Some("improved") => "Improved",
        Some("regressed") => "Regressed",
        Some("equivalent") => "Equivalent",
        Some("no_useful_effect") => "NoUsefulEffect",
        _ => "Unverified",
    }
}

fn cell(studies: &[&Value], response: &Value, build: &str, profile: &str) -> Value {
    let (items, unverified): (Vec<_>, Vec<_>) = measured(studies, response, build, profile)
        .into_iter()
        .partition(|item| item.verified);
    let ran: Vec<&Measured> = items.iter().filter(|item| completed(item, build)).collect();
    let present = if items.is_empty() {
        "Unknown"
    } else {
        "Verified"
    };
    // An unmatched flag covers the whole study and includes an unobserved runtime, so it proves no mismatch.
    let activated = if !ran.is_empty() && ran.iter().all(|item| item.runtime_matched) {
        "Verified"
    } else {
        "Unverified"
    };
    // A failure names a slot, not a build, so a study with any failure says nothing either way; that includes a
    // study in which this build never completed.
    let failed = items.iter().chain(&unverified).any(|item| {
        item.report["failures"]
            .as_array()
            .is_some_and(|failures| !failures.is_empty())
    });
    let stable = if ran.is_empty() || failed {
        "Unknown"
    } else {
        "Verified"
    };
    let restore = if !items.is_empty() && response["verdict"]["restoration_verified"] == true {
        "Verified"
    } else {
        "Unknown"
    };
    let values = [
        present,
        present,
        activated,
        activated,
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
