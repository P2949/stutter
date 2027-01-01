//! What a redacted copy may still name (PLAN 5, report gate). Redaction replaces what is known to be private; this is
//! the other half, a closed list of what may remain, so an unknown kind of local name refuses the copy instead of
//! leaving it. An absolute path may only lie under a system root that names no user, and a key of a JSON object is a
//! plain schema word, never data.

use serde_json::Value;

/// The first component of the absolute paths a copy may keep: the Nix store and kernel interfaces name no one.
const SYSTEM_ROOTS: [&str; 7] = ["nix", "proc", "sys", "dev", "usr", "etc", "run"];

/// A path starts after whitespace, a quote or punctuation that introduces a value, so a URL's slashes and `a/b` are not
/// paths.
fn starts_path(before: Option<char>) -> bool {
    before.is_none_or(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '=' | '(' | '[' | ':' | ',' | ';' | '{' | '<'
            )
    })
}

/// Whether `text` holds an absolute path outside the system roots.
pub fn unlisted_path(text: &str) -> bool {
    text.char_indices().any(|(at, c)| {
        // `file:///mnt/x` holds `/mnt/x`, although the slash before it is a slash.
        let before = &text[..at];
        if c != '/' || !(starts_path(before.chars().next_back()) || before.ends_with("file://")) {
            return false;
        }
        let rest = &text[at + 1..];
        let first = rest
            .split(|c: char| c == '/' || super::export::ends_path(c))
            .next()
            .unwrap_or("");
        // A bare slash, a placeholder such as `/<HOME>` or a lone `/` is not a place on this machine.
        !first.is_empty()
            && first.starts_with(|c: char| c.is_ascii_alphanumeric())
            && !SYSTEM_ROOTS.contains(&first)
            && !(first.len() <= 1)
    })
}

/// The files a bundle defines besides its manifest, which the copy replaces with its own; nothing else may be copied.
pub(super) const FILES: [&str; 11] = [
    "campaign-summary.md",
    "report.json",
    "crosswalk-34.json",
    "capability-matrix.json",
    "proton-comparison.json",
    "diagnosis-oracle.json",
    "action-transactions.json",
    "excluded-and-blocked.json",
    "source-integrity.json",
    "restore-proof.json",
    "verify-result.json",
];

pub(crate) const RESTORE_BASIS: &str = "true only when the campaign planned an action study, every planned action and \
    pressure-control study is shown to have left nothing behind, and no research prefix still carries an unrestored \
    settings edit. Nothing left behind means: restored, with reconstructed receipts showing each acted-on process \
    returned to its original state and no issued worker token outstanding (a qualified study's receipts are also tied \
    to completed attempts treated On); or no mutation, or never started, in a study not called qualified; or blocked \
    or deferred before it had any study directory. Unknown is false and it is never inferred from other statuses. The \
    receipts are in action-transactions.json.";

/// The top-level keys each fixed-shape bundle file may hold; `None` for a name with no fixed shape.
pub fn schema_keys(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "crosswalk-34.json" => &["crosswalk_34", "gate_scope"],
        "capability-matrix.json" => &[
            "advanced_cases_3_2",
            "cell_status",
            "child_studies",
            "effective_graphics",
            "feature_controls",
            "feature_dispositions",
            "integration_coverage",
            "native_setting_values",
        ],
        "proton-comparison.json" => &["child_reports", "flat_campaign_report", "note"],
        "diagnosis-oracle.json" => &["note", "scored", "status", "studies"],
        "action-transactions.json" => &[
            "benefit_demonstrated",
            "note",
            "outcome_comparison",
            "receipts",
            "status",
            "studies",
        ],
        "excluded-and-blocked.json" => &["failure_codes", "studies"],
        "source-integrity.json" => &[
            "child_reports",
            "children_missing",
            "intent_sha256",
            "loaded_runtime_qualified",
            "raw_files_verified",
            "raw_native_files",
        ],
        "restore-proof.json" => &[
            "basis",
            "controller_cooldown",
            "outstanding_root_tokens",
            "restoration_verified",
        ],
        // The flat campaign report, `ResearchReportV1`; the optional keys appear only when it carries them.
        "report.json" => &[
            "arms",
            "attempts_completed",
            "attempts_scheduled",
            "attempts_sealed",
            "control",
            "failures",
            "gpu_load",
            "intent_sha256",
            "primary_metric",
            "schema_version",
            "treatment",
            "unqualified_evidence",
        ],
        // The serialized `Verdict`, exactly its fields (a test keeps the two in step).
        "verify-result.json" => &[
            "child_reports_verified",
            "child_studies_qualified",
            "disposition",
            "final_gate_qualified",
            "gates",
            "historical_evidence_qualified",
            "historical_notes",
            "loaded_runtime_qualified",
            "qualification_scope",
            "raw_files_verified",
            "reconstruction_passed",
            "restoration_verified",
        ],
        _ => return None,
    })
}

/// Whether the values of the fields of `name` that have a closed set of values are in it: the verdict's `disposition` and
/// the names of its gates. Free-text fields have no closed set and are not judged here.
pub fn values_are_listed(name: &str, value: &Value) -> bool {
    if name != "verify-result.json" {
        return true;
    }
    let disposition = value.get("disposition").is_none_or(|found| {
        found.as_str().is_some_and(|text| {
            [
                "AbortedHealth",
                "Qualified",
                "PartiallyQualified",
                "Unverified",
            ]
            .contains(&text)
        })
    });
    let gates = value
        .get("gates")
        .and_then(Value::as_array)
        .is_none_or(|gates| {
            gates.iter().all(|gate| {
                gate.get("gate")
                    .and_then(Value::as_str)
                    .is_some_and(|name| {
                        name.len() == 2
                            && name.starts_with('G')
                            && name.as_bytes()[1].is_ascii_digit()
                    })
            })
        });
    disposition && gates
}

fn is_or_null(value: &Value, predicate: impl FnOnce(&Value) -> bool) -> bool {
    value.is_null() || predicate(value)
}

#[path = "final_bundle_allowlist_projection.rs"]
mod projection;
use projection::{
    action_comparisons, action_latency, action_receipts, advanced_case_projection,
    completed_processes, crosswalk, diagnosis_oracle, feature_effect, feature_states, gate_scope,
    integration_coverage, mapped_difference, object_fields, observation, outside_work, planner,
    prefix_cohort, secondary, study_summaries, telemetry_receipts,
};
pub(in crate::autotune::research) fn child_rows(value: &Value, with_report: bool) -> bool {
    const KEYS: &[&str] = &[
        "study",
        "profile",
        "stage",
        "study_result",
        "reconstruction",
        "raw_files_verified",
        "problem",
        "action_receipts",
        "action_latency_result",
        "prefix_cohort",
        "replication",
        "telemetry_receipts",
        "completed_attempts",
        "completed_processes",
        "report",
        "frame_population",
        "feature_evidence",
        "observed_probe",
        "feature_effect",
        "mapped_difference",
        "feature_states",
        "outside_work",
        "observation",
        "planner",
        "secondary",
        "signals",
    ];
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            let Some(object) = row.as_object() else {
                return false;
            };
            let nullable = |key: &str, predicate: fn(&Value) -> bool| {
                object
                    .get(key)
                    .is_some_and(|value| is_or_null(value, predicate))
            };
            let optional = |key: &str, predicate: fn(&Value) -> bool| {
                object
                    .get(key)
                    .is_none_or(|value| is_or_null(value, predicate))
            };
            object.keys().all(|key| KEYS.contains(&key.as_str()))
                && object.get("study").is_some_and(Value::is_string)
                && nullable("profile", |value| {
                    ["cpu", "gpu", "long"].contains(&value.as_str().unwrap_or(""))
                })
                && nullable("stage", |value| {
                    [
                        "screen",
                        "pilot",
                        "confirm",
                        "holdout",
                        "matched_cachy_os",
                        "action",
                        "pressure_control",
                        "diagnosis",
                        "feature",
                        "init",
                    ]
                    .contains(&value.as_str().unwrap_or(""))
                })
                && nullable("study_result", |value| {
                    [
                        "qualified",
                        "unqualified",
                        "failed",
                        "deferred_budget",
                        "blocked",
                        "undecided",
                    ]
                    .contains(&value.as_str().unwrap_or(""))
                })
                && nullable("reconstruction", Value::is_boolean)
                && nullable("raw_files_verified", Value::is_boolean)
                && nullable("problem", |value| value == "EvidenceUnavailable")
                && nullable("action_receipts", action_receipts)
                && nullable("action_latency_result", action_latency)
                && nullable("prefix_cohort", prefix_cohort)
                && nullable("replication", |value| {
                    [
                        "reproduced",
                        "reproduced_null",
                        "contradicted",
                        "undetermined",
                    ]
                    .contains(&value.as_str().unwrap_or(""))
                })
                && nullable("telemetry_receipts", telemetry_receipts)
                && nullable("completed_attempts", |value| {
                    value
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_u64))
                })
                && nullable("completed_processes", completed_processes)
                && projection::child_receipt_attempts_match(row)
                && (!with_report
                    || (nullable("report", Value::is_object)
                        && object
                            .get("report")
                            .is_none_or(|report| report.is_null() || report_is_typed(report))))
                && optional("frame_population", |value| {
                    value == "PresentedFramesIncludeGeneratedOnes"
                })
                && optional("feature_evidence", |value| {
                    [
                        "MonitorRecordedStoppedAndRunningTheEffectIsTheObservationOverhead",
                        "GameReportedSettingInUseNotAMeasuredEffectAndNotAProtonComparison",
                        "BackendWitnessedInUseNotAMeasuredEffect",
                        "MonitorRecordedProbeOffAndOnTheEffectIsThatProbesOverhead",
                    ]
                    .contains(&value.as_str().unwrap_or(""))
                })
                && optional("observed_probe", |value| {
                    super::PROBE_FACTORS.contains(&value.as_str().unwrap_or(""))
                })
                && optional("feature_effect", feature_effect)
                && optional("mapped_difference", mapped_difference)
                && optional("feature_states", feature_states)
                && optional("outside_work", outside_work)
                && optional("observation", observation)
                && optional("planner", planner)
                && optional("secondary", secondary)
                && optional("signals", crate::autotune::research::signals::is_typed)
        })
    })
}

fn gate_rows(value: &Value) -> bool {
    value.as_array().is_some_and(|gates| {
        gates.iter().all(|gate| {
            object_fields(gate, &["gate", "accepted", "blockers"], &["notes"])
                && gate.get("gate").is_some_and(Value::is_string)
                && ["G0", "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9"]
                    .contains(&gate["gate"].as_str().unwrap_or(""))
                && gate.get("accepted").is_some_and(Value::is_boolean)
                && gate.get("blockers").is_some_and(projection::strings)
                && gate.get("notes").is_none_or(projection::strings)
        })
    })
}

/// Types for the closed redacted projection. This is applied before writing and again to independently reopened files.
#[cfg(test)]
pub fn typed_projection_holds(name: &str, value: &Value) -> bool {
    typed_projection_holds_with_local(name, value, &super::export::Local::default())
}

pub(super) fn typed_projection_holds_with_local(
    name: &str,
    value: &Value,
    local: &super::export::Local,
) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    let field = |key: &str| object.get(key);
    let array_or_null = |key| field(key).is_some_and(|value| is_or_null(value, Value::is_array));
    match name {
        "report.json" => report_is_typed(value),
        "crosswalk-34.json" => {
            field("crosswalk_34").is_some_and(|value| crosswalk(value, local))
                && field("gate_scope").is_some_and(gate_scope)
        }
        "capability-matrix.json" => {
            field("advanced_cases_3_2")
                .is_some_and(|value| advanced_case_projection(value, local))
                && field("child_studies").is_some_and(study_summaries)
                && field("cell_status")
                    .is_some_and(crate::autotune::research::crosswalk::cell_status::is_grid)
                && field("effective_graphics").is_some_and(projection::effective_graphics)
                && field("feature_dispositions").is_some_and(|value| {
                    value == &Value::Array(super::dispositions())
                        &&
                    value.as_array().is_some_and(|rows| {
                        rows.iter().all(|row| {
                            row.is_object()
                                && object_fields(row, &["source", "factor", "disposition"], &[])
                                && [
                                    "ValveStable",
                                    "ValveExperimental",
                                    "CachyOs",
                                    "CachyOsV3",
                                    "Ge",
                                    "Em",
                                ]
                                .contains(&row["source"].as_str().unwrap_or(""))
                                && [
                                    "WineWayland",
                                    "Vkd3dLowLatency",
                                    "NtSync",
                                    "Fsr4",
                                    "FrameGeneration",
                                    "AntiLag2",
                                    "Gamescope",
                                    "AudioBackend",
                                    "InputBackend",
                                    "Hdr",
                                    "NativeUpscaler",
                                    "NativeFrameGeneration",
                                    "StutterObservation",
                                    "ObserveGpuSampling",
                                    "ObserveDrmFence",
                                    "ObserveKmsTiming",
                                    "ObserveCpuPerf",
                                ]
                                .contains(&row["factor"].as_str().unwrap_or(""))
                                && [
                                    "NotApplicable",
                                    "Unavailable",
                                    "NotObservable",
                                    "ControlAvailableNotFunctionallyProven",
                                    "FunctionallyProven",
                                ]
                                .contains(&row["disposition"].as_str().unwrap_or(""))
                        })
                    })
                })
                && field("feature_controls").is_some_and(|value| {
                    value == &Value::Array(super::controls())
                })
                && field("native_setting_values")
                    .is_some_and(projection::native_setting_values)
                && field("integration_coverage")
                    .is_some_and(|value| integration_coverage(value, local))
        }
        "proton-comparison.json" => {
            field("note").is_some_and(|note| {
                note == "in funnel mode the comparison is in the verified child reports; the flat campaign report covers only the flat schedule"
            })
                && field("flat_campaign_report").is_some_and(|report| {
                    is_or_null(report, Value::is_object)
                        && (report.is_null() || report_is_typed(report))
                })
                && field("child_reports").is_some_and(|value| child_rows(value, true))
        }
        "diagnosis-oracle.json" => {
            field("note").is_some_and(|note| {
                note == "the diagnosis is judged only by scored cases whose ground truth was frozen before the output was captured (see `scored`) and by a qualified live CP-LONG study"
            })
                && field("scored").is_some_and(diagnosis_oracle)
                && field("status").is_some_and(|status| {
                    ["NotPlanned", "Qualified", "NotEvaluated", "NotQualified"]
                        .contains(&status.as_str().unwrap_or(""))
                })
                && field("studies").is_some_and(study_summaries)
        }
        "action-transactions.json" => {
            field("benefit_demonstrated").is_some_and(Value::is_boolean)
                && field("note").is_some_and(|note| {
                    note == "status says whether the action was safely applied and restored; benefit_demonstrated says only whether the off/on comparison found an improvement; transactions come from the normal controller and root worker only"
                })
                && field("outcome_comparison").is_some_and(action_comparisons)
                && array_or_null("receipts")
                && field("status").is_some_and(|status| {
                    ["NotPlanned", "Qualified", "NotEvaluated", "NotQualified", "ReceiptsMissing"]
                        .contains(&status.as_str().unwrap_or(""))
                })
                && field("studies").is_some_and(study_summaries)
        }
        "excluded-and-blocked.json" => {
            field("studies").is_some_and(study_summaries)
                && field("failure_codes")
                    .is_some_and(crate::autotune::research::report::failures::codes_are_typed)
        }
        "source-integrity.json" => {
            let intent = field("intent_sha256").is_some_and(|value| {
                is_or_null(value, |sha| {
                    sha.as_str().is_some_and(|sha| {
                        sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                    })
                })
            });
            let raw = field("raw_native_files").is_some_and(raw_native_summary);
            let raw_verified = field("raw_files_verified")
                .is_some_and(|value| is_or_null(value, Value::is_boolean));
            let runtime = field("loaded_runtime_qualified")
                .is_some_and(|value| is_or_null(value, Value::is_boolean));
            let children = field("child_reports").is_some_and(|value| child_rows(value, false));
            let missing = array_or_null("children_missing");
            intent && raw && raw_verified && runtime && children && missing
        }
        "restore-proof.json" => {
            field("restoration_verified").is_some_and(Value::is_boolean)
                && field("basis").is_some_and(|basis| basis == RESTORE_BASIS)
                && field("controller_cooldown").is_some_and(|value| {
                    value.is_null()
                        || crate::autotune::research::cooldown_record::typed(Some(value)).is_some()
                })
                && field("outstanding_root_tokens")
                    .is_some_and(|value| value.is_null() || value.is_u64())
        }
        "verify-result.json" => {
            [
                "child_reports_verified",
                "child_studies_qualified",
                "final_gate_qualified",
                "historical_evidence_qualified",
                "loaded_runtime_qualified",
                "raw_files_verified",
                "reconstruction_passed",
                "restoration_verified",
            ]
            .iter()
            .all(|key| field(key).is_some_and(Value::is_boolean))
                && field("disposition").is_some_and(Value::is_string)
                && field("qualification_scope").is_some_and(|value| {
                    [
                        "QualifiedEndToEnd",
                        "QualifiedWithExcludedOptionalFeatures",
                        "QualifiedWithJustifiedAbstention",
                    ]
                    .contains(&value.as_str().unwrap_or(""))
                })
                && field("historical_notes").is_some_and(projection::strings)
                && field("gates").is_some_and(gate_rows)
        }
        _ => false,
    }
}

fn raw_native_summary(value: &Value) -> bool {
    value.is_null()
        || (object_fields(value, &["status", "detail"], &[])
            && ["replayed", "failed"].contains(&value["status"].as_str().unwrap_or(""))
            && object_fields(
                &value["detail"],
                &["completed", "verified", "failed_attempts", "problems"],
                &[],
            )
            && ["completed", "verified", "failed_attempts"]
                .iter()
                .all(|key| value["detail"][*key].is_u64())
            && value["detail"]["problems"].as_array().is_some_and(|rows| {
                rows.iter().all(|row| {
                    object_fields(row, &["slot_index", "reason"], &[])
                        && row["slot_index"].is_u64()
                        && row["reason"] == "EvidenceUnavailable"
                })
            }))
        || (object_fields(value, &["status", "reason"], &[])
            && value["status"] == "error"
            && value["reason"] == "EvidenceUnavailable")
}

pub fn listed_file(name: &str) -> bool {
    FILES.contains(&name)
}

/// Whether `text` holds a path that climbs out of where it starts (`../x`, `a/../b`).
pub fn parent_component(text: &str) -> bool {
    text.match_indices("..").any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + 2..].chars().next();
        let opens = before.is_none_or(|c| c == '/' || starts_path(Some(c)));
        let closes = after.is_none_or(|c| c == '/' || c.is_whitespace() || c == '"');
        (opens && after == Some('/')) || (before == Some('/') && closes)
    })
}

/// Whether `report.json` is exactly a campaign report: it reads as the typed report and writes back as the very same
/// document, so a field the type does not name (at any depth), a value of the wrong type or a stray key is not the report
/// and nothing outside the type is carried into a copy.
pub fn report_is_typed(value: &Value) -> bool {
    use super::super::super::{analysis::Refused, report::ResearchReportV1};

    let Ok(report) = serde_json::from_value::<ResearchReportV1>(value.clone()) else {
        return false;
    };
    let digest = |text: &str| {
        text.len() == 64
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    let refusals = [
        Refused::InvalidRule,
        Refused::ContextDrift,
        Refused::TooFewPairs,
        Refused::TooManyPairs,
        Refused::NonFinite,
        Refused::NonPositiveBaseline,
        Refused::NonPositiveCandidate,
        Refused::UnequalPairing,
    ];
    matches!(report.schema_version, 1..=3)
        && digest(&report.intent_sha256)
        && report.failures.iter().all(|failure| {
            use crate::autotune::research::report::failures::{is_code, plan_code};
            is_code(&failure.code) && failure.failure_code == plan_code(&failure.code)
        })
        && report.primary_metric.as_deref().is_none_or(|metric| {
            metric
                == super::super::super::analysis::NativeMetric::P99FrameMs
                    .name_and_unit()
                    .0
        })
        && report.arms.iter().all(|arm| {
            let status = matches!(
                arm.status.as_str(),
                "native_context_consistent_unqualified"
                    | "unqualified_provenance"
                    | "ActionMetricUnavailable"
                    | "refused_NoFrozenRule"
            ) || refusals
                .iter()
                .any(|refused| arm.status == format!("refused_{refused:?}"));
            status
                && arm.rule_sha256.as_deref().is_none_or(digest)
                && arm.numeric_verdict.as_deref().is_none_or(|verdict| {
                    matches!(
                        verdict,
                        "improved"
                            | "regressed"
                            | "equivalent"
                            | "no_useful_effect"
                            | "inconclusive"
                    )
                })
        })
        && serde_json::to_value(report).is_ok_and(|again| &again == value)
}

/// Whether every object key in `value` is a plain schema word.
pub fn keys_are_words(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().all(|(key, item)| {
            !key.is_empty()
                && key.len() <= 64
                && key.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'_' | b'-' | b'.' | b':' | b'<' | b'>')
                })
                && keys_are_words(item)
        }),
        Value::Array(items) => items.iter().all(keys_are_words),
        _ => true,
    }
}

#[cfg(test)]
#[path = "final_bundle_allowlist_tests.rs"]
mod tests;
