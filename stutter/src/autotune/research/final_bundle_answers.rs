//! The final report's seven questions (PLAN 7.2), answered separately from the verified response alone, and a
//! statement of what was not measured. Nothing here is computed: a fact the response does not carry is said to be
//! absent, never filled in.

use std::{collections::BTreeMap, fmt::Write};

use serde_json::Value;

use super::super::{
    child_rows, crosswalk, feature::dispositions as feature_dispositions, result_of, stage_of,
    studies,
};

#[path = "final_bundle_blockers.rs"]
pub(super) mod blockers;
#[path = "final_bundle_ranking.rs"]
mod ranking;
#[cfg(test)]
pub(in crate::autotune::research) use ranking::front as ranking_front;

fn text(value: &Value) -> String {
    match value {
        Value::Null => "unknown".to_owned(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// The study's plan entry, as `profile stage`.
fn label(row: &Value) -> String {
    format!(
        "{} {} ({})",
        text(&row["profile"]),
        text(&row["stage"]),
        text(&row["study"])
    )
}

/// A child counts as a result only if it qualified, reconstructed, had its raw files verified and has no problem.
fn qualified(row: &Value) -> bool {
    row["study_result"] == "qualified"
        && row["reconstruction"] == true
        && row["raw_files_verified"] == true
        && row["problem"].is_null()
}

/// A configuration is claimed only for a campaign that itself passed: a study that reconstructs inside a campaign whose
/// final gate, loaded runtime or raw files did not is not a recommendation.
fn campaign_supports_claims(response: &Value) -> bool {
    [
        "final_gate_qualified",
        "loaded_runtime_qualified",
        "raw_files_verified",
        "restoration_verified",
    ]
    .iter()
    .all(|field| response["verdict"][*field] == true)
}

fn arms(row: &Value) -> impl Iterator<Item = &Value> {
    row.pointer("/report/arms")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// One conclusion per scenario, never across them: only a holdout that reproduced its confirmation says anything.
fn conclusion(out: &mut String, response: &Value, rows: &[Value]) {
    out.push_str("\n## Conclusion\n\n");
    if !campaign_supports_claims(response) {
        out.push_str(
            "- Inconclusive: the campaign did not pass its final gate with a qualified loaded runtime, verified raw files \
             and verified restoration, so no configuration is claimed.\n",
        );
        return;
    }
    let mut any = false;
    for row in rows
        .iter()
        .filter(|row| row["stage"] == "holdout" && qualified(row))
    {
        let better: Vec<String> = arms(row)
            .filter(|arm| arm["numeric_verdict"] == "improved")
            .map(|arm| text(&arm["source"]))
            .collect();
        let line = match row["replication"].as_str() {
            Some("reproduced") if !better.is_empty() => format!(
                "best source-qualified configuration: {}, reproduced on its holdout",
                better.join(", ")
            ),
            Some("reproduced") => {
                "the confirmation reproduced on its holdout and no candidate improved on the control".to_owned()
            }
            Some("reproduced_null") => "no useful difference, reproduced on its holdout".to_owned(),
            _ => continue,
        };
        any = true;
        let _ = writeln!(out, "- {}: {line}.", label(row));
    }
    if !any {
        out.push_str(
            "- Inconclusive: no confirmed comparison was reproduced on a qualified holdout, so no best configuration is \
             claimed.\n",
        );
    }
}

fn tools_and_features(out: &mut String, rows: &[Value]) {
    out.push_str("\n## (a) Which tools launched and which features activated\n\n");
    // A tool is shown to have launched by a verified child that measured pairs with it.
    let mut pairs: BTreeMap<String, u64> = BTreeMap::new();
    for row in rows.iter().filter(|row| qualified(row)) {
        for arm in arms(row) {
            let seen = pairs.entry(text(&arm["source"])).or_default();
            *seen = seen.saturating_add(arm["pairs"].as_u64().unwrap_or(0));
        }
    }
    if pairs.values().all(|count| *count == 0) {
        out.push_str("- No tool is shown by a verified child report to have been measured.\n");
    }
    for (source, count) in pairs.iter().filter(|(_, count)| **count > 0) {
        let _ = writeln!(
            out,
            "- {source}: {count} measured pairs in verified child reports."
        );
    }
    let features: Vec<&Value> = rows
        .iter()
        .filter(|row| row["stage"] == "feature")
        .collect();
    if features.is_empty() {
        out.push_str(
            "- No feature study has a child report: no feature is shown to have activated.\n",
        );
    }
    for row in features {
        let _ = writeln!(
            out,
            "- Feature study {}: {}; witness: {}.",
            label(row),
            text(&row["study_result"]),
            row["feature_evidence"]
                .as_str()
                .unwrap_or("none, so activation is not established"),
        );
        if let Some(probe) = row["observed_probe"].as_str() {
            let _ = writeln!(out, "  - {probe}: {}.", recommendation(row));
        }
    }
}

/// What one probe's overhead study recommends for enabling it (PLAN CP-OBS-OVERHEAD). Only a verified, qualified
/// comparison recommends anything.
fn recommendation(row: &Value) -> &'static str {
    let verdict = row["feature_effect"]["numeric_verdict"].as_str();
    match verdict.filter(|_| qualified(row)) {
        Some("equivalent" | "no_useful_effect") => {
            "its overhead stayed within the study's margin, so it may be enabled when its evidence is wanted"
        }
        Some("regressed") => {
            "it costs measurably, so keep it off unless a diagnosis needs its evidence"
        }
        _ => "its overhead is not resolved, so no recommendation is made",
    }
}

fn scenario_results(out: &mut String, rows: &[Value], campaign_passed: bool) {
    out.push_str("\n## (b) Which comparisons produced a valid FPS or tail result\n\n");
    let mut any = false;
    for row in rows
        .iter()
        .filter(|row| row["profile"] != "long" && row["frame_population"].is_null())
    {
        for arm in arms(row).filter(|arm| !arm["numeric_verdict"].is_null()) {
            if !qualified(row) {
                continue;
            }
            any = true;
            let _ = writeln!(
                out,
                "- {}: {} {} over {} pairs, mean effect {}% (interval {}% to {}%), metric {}.",
                label(row),
                text(&arm["source"]),
                text(&arm["numeric_verdict"]),
                text(&arm["pairs"]),
                text(&arm["mean_effect_percent"]),
                text(&arm["ci_low_percent"]),
                text(&arm["ci_high_percent"]),
                row.pointer("/report/primary_metric")
                    .and_then(Value::as_str)
                    .unwrap_or("average FPS"),
            );
        }
    }
    if !any {
        out.push_str("- None: no qualified, verified comparison carries a numeric verdict.\n");
    }
    // Stated apart: a rate that counts generated frames is not a valid FPS comparison.
    for row in rows.iter().filter(|row| !row["frame_population"].is_null()) {
        for arm in arms(row).filter(|_| qualified(row)) {
            let _ = writeln!(
                out,
                "- Not counted: {}: presented frame rate changed {}% with generated frames included (interval {}% to \
                 {}%). No performance verdict: it is not engine, simulation or input performance.",
                label(row),
                text(&arm["mean_effect_percent"]),
                text(&arm["ci_low_percent"]),
                text(&arm["ci_high_percent"]),
            );
        }
    }
    secondary_figures(out, rows, campaign_passed);
}

/// The dossiers of the tools that can own a scheduling or power decision beside Stutter.
const OWNER_ROWS: [&str; 6] = ["5.1", "5.2", "5.3", "5.4", "5.5", "5.7"];

fn secondary_figures(out: &mut String, rows: &[Value], campaign_passed: bool) {
    out.push_str("\nSecondary figures per build (descriptive; no verdict rests on them):\n\n");
    let mut any = false;
    for row in rows {
        for (build, figures) in row["secondary"].as_object().into_iter().flatten() {
            any = true;
            let value = |field: &str| text(&figures[field]);
            let mean = |field: &str| text(&figures[field]["mean"]);
            let _ = writeln!(
                out,
                "- {} {build}: {} of {} attempts failed; mean FPS {}, 1%-low FPS (mean of the slowest 1% of frames) {}, \
                 99th-percentile frame ms {} (game) and {} (Stutter); thermal-degraded windows {}, CPU and GPU \
                 power-limited windows {} and {}.",
                label(row),
                value("attempts_failed"),
                value("attempts_sealed"),
                mean("mean_fps"),
                mean("one_percent_low_fps"),
                mean("game_p99_frame_ms"),
                mean("stutter_p99_frame_ms"),
                value("thermal_degraded_windows"),
                value("cpu_power_limited_windows"),
                value("gpu_power_limited_windows"),
            );
        }
    }
    if !any {
        out.push_str("- None recorded.\n");
    }
    out.push_str(
        "\nRanking and multiobjective view, each within one study (descriptive; no global best is named):\n\n",
    );
    let before = out.len();
    for row in rows
        .iter()
        .filter(|row| row["profile"] != "long" && row["frame_population"].is_null())
    {
        ranking::describe(out, &label(row), row, campaign_passed && qualified(row));
    }
    if out.len() == before {
        out.push_str("- Nothing to rank.\n");
    }
}

fn correlated_layers(out: &mut String, response: &Value) {
    out.push_str(
        "\n## (c) Which layers are correlated with stutters, and what evidence was missing\n\n",
    );
    let scored = &response["diagnosis_oracle"];
    if scored.is_null() {
        out.push_str(
            "- No layer is stated as correlated with a stutter: there is no scored diagnosis.\n",
        );
    } else {
        let _ = writeln!(
            out,
            "- Only the scored diagnosis in diagnosis-oracle.json states a cause: {}.",
            scored
                .get("status")
                .or_else(|| scored.get("error"))
                .map_or_else(|| "see the file".to_owned(), text)
        );
    }
    let table = crosswalk(response);
    match table["observed_in_campaign"].as_u64() {
        Some(observed) => {
            let _ = writeln!(
                out,
                "- Integration dossiers this campaign supplied evidence for: {observed} of {}. Observing a source is \
                 not a correlation; the others and their reasons are in crosswalk-34.json.",
                text(&table["count"])
            );
        }
        None => out.push_str("- The integration crosswalk could not be established.\n"),
    }
    let owners: Vec<&str> = table["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["observed_disposition"] == "ObservedInCampaign")
        .filter_map(|row| row["id"].as_str())
        .filter(|id| OWNER_ROWS.contains(id))
        .collect();
    let _ = writeln!(
        out,
        "- Competing owners whose state was read: {}. Reading a state does not show that an owner acted.",
        if owners.is_empty() {
            "none".to_owned()
        } else {
            owners.join(", ")
        }
    );
}

fn operations(out: &mut String, rows: &[Value], planned: &[&Value]) {
    out.push_str("\n## (d) What Stutter considered, applied, kept or reverted\n\n");
    let mut any = false;
    for row in rows {
        for receipt in row["action_receipts"].as_array().into_iter().flatten() {
            any = true;
            let _ = writeln!(
                out,
                "- {}: {} on pid {}, transaction {}, controller ended it {} ({}).",
                label(row),
                text(&receipt["action"]),
                text(&receipt["pid"]),
                text(&receipt["transaction"]),
                text(&receipt["controller_ended"]),
                text(&receipt["controller_reason"]),
            );
        }
    }
    for study in planned
        .iter()
        .filter(|study| study["reason"] == "ActionNotIndicated")
    {
        any = true;
        let _ = writeln!(
            out,
            "- Study {}: the controller never applied the action (ActionNotIndicated).",
            text(&study["study_sha256"])
        );
    }
    if !any {
        out.push_str("- No applied action or recorded abstention.\n");
    }
    for row in rows.iter().filter(|row| row["planner"].is_object()) {
        planner_line(out, &label(row), &row["planner"]);
    }
    out.push_str(
        "- A study with no planner line recorded no counts: they are unknown, not zero. Worker transactions are checked \
         against these receipts at verification.\n",
    );
}

fn improvement(out: &mut String, rows: &[Value]) {
    out.push_str(
        "\n## (e) Whether a change improved GameRunnableLatency, and what it did to frames\n\n",
    );
    let mut any = false;
    for row in rows
        .iter()
        .filter(|row| row["action_latency_result"].is_object())
    {
        any = true;
        let latency = &row["action_latency_result"];
        let _ = writeln!(
            out,
            "- {}: decision {} over {} pairs{}.",
            label(row),
            text(&latency["decision"]),
            text(&latency["pairs"]),
            if qualified(row) {
                ""
            } else {
                "; the study is not qualified, so this is not a result"
            },
        );
    }
    if !any {
        out.push_str("- No improvement is shown: no study has a runnable-latency result.\n");
    }
    out.push_str(
        "- A long session has no native FPS, so no effect on frame rate is claimed from it. The foreground guard \
         values each decision used are in its receipts.\n",
    );
}

fn open_items(out: &mut String, planned: &[&Value]) {
    out.push_str("\n## (f) What remains inapplicable, unknown, ineligible or blocked\n\n");
    let mut any = false;
    for study in planned
        .iter()
        .filter(|study| result_of(study) != "qualified")
    {
        any = true;
        let _ = writeln!(
            out,
            "- Study {} ({} {}): {}{}.",
            text(&study["study_sha256"]),
            text(&study["profile"]),
            stage_of(study),
            result_of(study),
            study["reason"]
                .as_str()
                .filter(|reason| !reason.is_empty())
                .map(|reason| format!(", {reason} ({})", blockers::explain(reason)))
                .unwrap_or_default(),
        );
    }
    if !any {
        out.push_str("- No planned study is left unqualified.\n");
    }
    let mut cells: BTreeMap<String, u32> = BTreeMap::new();
    for cell in feature_dispositions() {
        *cells.entry(text(&cell["disposition"])).or_default() += 1;
    }
    let counts: Vec<String> = cells
        .iter()
        .map(
            |(what, n)| match blockers::lookup(what).and_then(|entry| entry.0) {
                Some(name) => format!("{what} [plan code {name}] {n}"),
                None => format!("{what} {n}"),
            },
        )
        .collect();
    let _ = writeln!(
        out,
        "- Feature cells by disposition (capability-matrix.json): {}.",
        counts.join(", ")
    );
}

fn restoration(out: &mut String, response: &Value, rows: &[Value]) {
    out.push_str("\n## (g) Restoration, cooldown, kept actions and the user's state\n\n");
    let verified = response.pointer("/verdict/restoration_verified") == Some(&Value::Bool(true));
    let _ = writeln!(
        out,
        "- Restoration {}.",
        if verified {
            "is verified: every applied action is restored and no research prefix keeps a settings edit"
        } else {
            "is NOT established: unknown is not restored (see restore-proof.json)"
        }
    );
    let receipts = rows
        .iter()
        .flat_map(|row| row["action_receipts"].as_array().into_iter().flatten());
    let kept = receipts
        .filter(|receipt| receipt["controller_ended"] == "kept")
        .count();
    let _ = writeln!(
        out,
        "- Receipts whose action the controller decided to keep: {kept}."
    );
    cooldown(out, response);
    out.push_str(
        "- Files outside the research prefixes and the actions above were not compared: their state is not attested.\n",
    );
}

fn cooldown(out: &mut String, response: &Value) {
    let Some(snapshot) =
        crate::autotune::research::cooldown_record::typed(response.get("controller_cooldown"))
    else {
        out.push_str(
            "- Remaining controller cooldown was not sealed for this campaign and is unknown here.\n",
        );
        return;
    };
    let left = |seconds: Option<u64>| {
        seconds.map_or_else(|| "none".to_owned(), |seconds| format!("{seconds} s"))
    };
    let _ = writeln!(
        out,
        "- Cooldown remaining when sealed (unix {}): controller {}, memory hold {}; {} action(s) in a timed cooldown, longest {}.",
        snapshot.captured_unix_seconds,
        left(snapshot.controller_remaining_seconds),
        left(snapshot.held_remaining_seconds),
        snapshot.actions_cooling,
        left(snapshot.longest_action_remaining_seconds),
    );
    let _ = writeln!(
        out,
        "- Root tokens issued and not restored when the campaign ended: {}.",
        snapshot.outstanding_root_tokens.map_or_else(
            || "unknown (the worker could not be asked)".to_owned(),
            |count| count.to_string()
        ),
    );
}

fn not_measured(out: &mut String) {
    out.push_str(
        "\n## Not measured\n\n\
         - Input-to-photon latency and optical display timing: no hardware source exists.\n\
         - Anything absent from the sealed evidence; missing data is unknown, not zero.\n\
         - A benefit of any product change, unless section (e) states a qualified result.\n",
    );
}

/// The seven answers and the statement of what was not measured, as Markdown.
pub(in super::super) fn section(response: &Value) -> String {
    let rows = child_rows(response, true);
    let planned = studies(response);
    let mut out = String::new();
    conclusion(&mut out, response, &rows);
    tools_and_features(&mut out, &rows);
    scenario_results(&mut out, &rows, campaign_supports_claims(response));
    correlated_layers(&mut out, response);
    operations(&mut out, &rows, &planned);
    improvement(&mut out, &rows);
    open_items(&mut out, &planned);
    restoration(&mut out, response, &rows);
    not_measured(&mut out);
    out
}

#[cfg(test)]
#[path = "final_bundle_answers_tests.rs"]
mod tests;

fn planner_line(out: &mut String, label: &str, planner: &Value) {
    let owner = planner["owner_denied"].as_u64().map_or_else(String::new, |count| {
        format!(", {count} of them only for another owner of the setting [plan code ExternalOwnerConflict]")
    });
    let worker = planner["worker_refused"]
        .as_u64()
        .map_or_else(String::new, |count| {
            format!(
                "; the root worker refused {count} applies before writing [plan code WorkerDenied]"
            )
        });
    let _ = writeln!(
        out,
        "- {label}: the planner evaluated {} times over {} windows, proposed {} affinity and {} cgroup candidates, and was \
         denied {} times{owner}{worker}.",
        text(&planner["evaluations"]),
        text(&planner["windows"]),
        text(&planner["affinity_candidates"]),
        text(&planner["cgroup_candidates"]),
        text(&planner["denied_evaluations"]),
    );
}

/// One gate of the campaign summary: its blockers, each with the plan's failure name where it has one. A note that
/// names a plan failure (a rejected frame source) is listed too, since it does not block the gate.
pub(in super::super) fn gate_line(gate: &Value) -> String {
    let codes = |field: &str| -> Vec<String> {
        gate[field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(
                |code| match blockers::lookup(code).and_then(|entry| entry.0) {
                    Some(name) => format!("{code} [plan code {name}]"),
                    None => code.to_owned(),
                },
            )
            .collect()
    };
    let (blockers, notes) = (codes("blockers"), codes("notes"));
    format!(
        "- {}: {}{}{}\n",
        gate["gate"].as_str().unwrap_or("?"),
        if gate["accepted"] == true {
            "accepted"
        } else {
            "not accepted"
        },
        if blockers.is_empty() {
            String::new()
        } else {
            format!(" ({})", blockers.join(", "))
        },
        if notes.is_empty() {
            String::new()
        } else {
            format!("; noted: {}", notes.join(", "))
        },
    )
}

#[cfg(test)]
mod gate_line_tests {
    use serde_json::json;

    use super::{gate_line, open_items, planner_line};

    #[test]
    fn the_report_names_an_unobservable_cell_and_an_owners_denial() {
        let mut out = String::new();
        open_items(&mut out, &[]);
        assert!(
            out.contains("NotObservable [plan code HDRProtocolMissing]"),
            "{out}"
        );
        let mut line = String::new();
        planner_line(
            &mut line,
            "study",
            &json!({ "denied_evaluations": 3, "owner_denied": 2, "worker_refused": 1 }),
        );
        assert!(
            line.contains("refused 1 applies before writing [plan code WorkerDenied]"),
            "{line}"
        );
        assert!(
            line.contains("denied 3 times, 2 of them only for another owner"),
            "{line}"
        );
    }

    #[test]
    fn a_gate_line_names_the_plan_failure_and_a_rejected_frame_source() {
        let line = gate_line(&json!({ "gate": "G3", "accepted": false,
            "blockers": ["ResidentObservationRunnableFloor"], "notes": ["FramePrimaryClaimRejected"] }));
        assert_eq!(
            line,
            "- G3: not accepted (ResidentObservationRunnableFloor [plan code NoGameRunnableSamples]); \
             noted: FramePrimaryClaimRejected [plan code UntrustedFrameSource]\n"
        );
        assert_eq!(
            gate_line(&json!({ "gate": "G0", "accepted": true, "blockers": [] })),
            "- G0: accepted\n"
        );
    }
}
