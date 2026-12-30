//! Exact nested validators for the redacted research bundle.

use serde_json::Value;

pub(super) fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn plain_setting(value: &Value) -> bool {
    value.as_str().is_some_and(|text| {
        !text.is_empty()
            && text.len() <= 32
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b" _.-".contains(&byte))
    })
}

/// The campaign's requested native values and quality modes are carried as exact, bounded identities.
pub(super) fn native_setting_values(value: &Value) -> bool {
    let Some(rows) = value.as_array() else {
        return false;
    };
    let mut factors = std::collections::BTreeSet::new();
    rows.iter().all(|row| {
        let Some(object) = row.as_object() else {
            return false;
        };
        let factor = row.get("factor").and_then(Value::as_str).unwrap_or("");
        let valid_factor = ["native_upscaler", "native_frame_generation"].contains(&factor);
        let keys_valid = object
            .keys()
            .all(|key| ["factor", "value", "mode"].contains(&key.as_str()))
            && object.contains_key("factor")
            && object.contains_key("value");
        let value_valid = plain_setting(&row["value"])
            && !row["value"]
                .as_str()
                .is_some_and(|text| text.eq_ignore_ascii_case("off"));
        let mode_valid = match row.get("mode") {
            None => true,
            Some(mode) => {
                factor == "native_upscaler"
                    && object_fields(mode, &["option", "value"], &[])
                    && ["FSR2", "FSR3", "FSR4"].contains(&mode["option"].as_str().unwrap_or(""))
                    && plain_setting(&mode["value"])
            }
        };
        valid_factor && keys_valid && value_valid && mode_valid && factors.insert(factor)
    })
}

pub(super) fn effective_graphics(value: &Value) -> bool {
    object_fields(
        value,
        &[
            "confirmed",
            "contradicted",
            "unproven",
            "not_specified",
            "all_resolutions_confirmed",
            "note",
        ],
        &[],
    ) && ["confirmed", "contradicted", "unproven", "not_specified"]
        .iter()
        .all(|key| value[*key].is_u64())
        && value["all_resolutions_confirmed"].is_boolean()
        && value["note"]
            == "unproven means the game's own result did not report the rendered resolution; it is never assumed to match"
}

pub(super) fn object_fields(value: &Value, required: &[&str], optional: &[&str]) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    required.iter().all(|key| object.contains_key(*key))
        && object
            .keys()
            .all(|key| required.contains(&key.as_str()) || optional.contains(&key.as_str()))
}

fn is_or_null(value: &Value, predicate: impl FnOnce(&Value) -> bool) -> bool {
    value.is_null() || predicate(value)
}

pub(super) fn arm_status(status: &str) -> bool {
    [
        "native_context_consistent_unqualified",
        "unqualified_provenance",
        "ActionMetricUnavailable",
        "refused_InvalidRule",
        "refused_ContextDrift",
        "refused_TooFewPairs",
        "refused_TooManyPairs",
        "refused_NonFinite",
        "refused_NonPositiveBaseline",
        "refused_NonPositiveCandidate",
        "refused_UnequalPairing",
    ]
    .contains(&status)
}

pub(super) fn feature_effect(value: &Value) -> bool {
    object_fields(
        value,
        &["status", "pairs", "numeric_verdict"],
        &[
            "mean_effect_percent",
            "ci_low_percent",
            "ci_high_percent",
            "presented_rate_change_percent",
        ],
    ) && arm_status(value["status"].as_str().unwrap_or(""))
        && value["pairs"].is_u64()
        && is_or_null(&value["numeric_verdict"], |verdict| {
            [
                "improved",
                "regressed",
                "equivalent",
                "no_useful_effect",
                "inconclusive",
            ]
            .contains(&verdict.as_str().unwrap_or(""))
        })
        && [
            "mean_effect_percent",
            "ci_low_percent",
            "ci_high_percent",
            "presented_rate_change_percent",
        ]
        .iter()
        .all(|key| {
            value
                .get(*key)
                .is_none_or(|v| is_or_null(v, Value::is_number))
        })
}

pub(super) fn mapped_difference(value: &Value) -> bool {
    object_fields(
        value,
        &[
            "only_on",
            "only_on_total",
            "only_off",
            "only_off_total",
            "varying_within_a_treatment",
            "every_scan_complete",
        ],
        &[],
    ) && ["only_on", "only_off"].iter().all(|key| {
        value[*key]
            .as_array()
            .is_some_and(|a| a.iter().all(Value::is_string))
    }) && [
        "only_on_total",
        "only_off_total",
        "varying_within_a_treatment",
    ]
    .iter()
    .all(|key| value[*key].is_u64())
        && value["every_scan_complete"].is_boolean()
}

pub(super) fn feature_states(value: &Value) -> bool {
    object_fields(
        value,
        &["configured", "activated", "functional", "measured"],
        &[],
    ) && value["configured"].is_boolean()
        && is_or_null(&value["activated"], Value::is_boolean)
        && [
            "Unknown",
            "No",
            "GameReportedSelectionOnly",
            "BackendWitnessedOnly",
        ]
        .contains(&value["functional"].as_str().unwrap_or(""))
        && value["measured"].is_boolean()
}

pub(super) fn planner(value: &Value) -> bool {
    object_fields(
        value,
        &[
            "windows",
            "evaluations",
            "denied_evaluations",
            "affinity_candidates",
            "cgroup_candidates",
        ],
        &["owner_denied", "worker_refused"],
    ) && ["owner_denied", "worker_refused"]
        .iter()
        .all(|key| value.get(*key).is_none_or(Value::is_u64))
        && [
            "windows",
            "evaluations",
            "denied_evaluations",
            "affinity_candidates",
            "cgroup_candidates",
        ]
        .iter()
        .all(|key| value[*key].is_u64())
}

pub(super) fn outside_work(value: &Value) -> bool {
    const KEYS: &[&str] = &[
        "state",
        "units_per_second_off",
        "units_per_second_on",
        "rate_scope",
        "exposure_units_per_second_off",
        "exposure_units_per_second_on",
        "attempts",
        "failed_tries",
        "treated_attempts_without_exposure",
        "exposure_overlap_seconds",
        "load_seconds",
        "attempt_seconds",
        "early_exits",
        "safety_threshold",
        "verdict",
    ];
    object_fields(value, KEYS, &[])
        && [
            "units_per_second_off",
            "units_per_second_on",
            "exposure_units_per_second_off",
            "exposure_units_per_second_on",
        ]
        .iter()
        .all(|key| is_or_null(&value[*key], Value::is_number))
        && crate::autotune::research::driver_attempts::OUTSIDE_STATES
            .contains(&value["state"].as_str().unwrap_or(""))
        && value["rate_scope"] == "WholeLoad"
        && [
            "attempts",
            "failed_tries",
            "treated_attempts_without_exposure",
            "exposure_overlap_seconds",
            "load_seconds",
            "attempt_seconds",
            "early_exits",
        ]
        .iter()
        .all(|key| value[*key].is_u64())
        && value["safety_threshold"] == "CompileSlowdownAtMost25Percent"
        && is_or_null(&value["verdict"], |v| {
            ["Within", "Starved"].contains(&v.as_str().unwrap_or(""))
        })
}

pub(super) fn observation(value: &Value) -> bool {
    object_fields(
        value,
        &[
            "controller_cpu_ticks_per_second_off",
            "controller_cpu_ticks_per_second_on",
            "worker_cpu",
            "kernel_probe_cpu",
        ],
        &[],
    ) && [
        "controller_cpu_ticks_per_second_off",
        "controller_cpu_ticks_per_second_on",
    ]
    .iter()
    .all(|key| is_or_null(&value[*key], Value::is_number))
        && value["worker_cpu"] == "NotMeasured"
        && value["kernel_probe_cpu"] == "Unavailable"
}

pub(super) fn secondary(value: &Value) -> bool {
    let Some(builds) = value.as_object() else {
        return false;
    };
    const KEYS: &[&str] = &[
        "attempts_sealed",
        "attempts_failed",
        "mean_fps",
        "one_percent_low_fps",
        "game_p99_frame_ms",
        "stutter_p99_frame_ms",
        "observed_windows",
        "thermal_degraded_windows",
        "cpu_power_limited_windows",
        "gpu_power_limited_windows",
        "peak_cpu_millidegrees",
        "peak_gpu_millidegrees",
    ];
    builds.values().all(|row| {
        object_fields(row, KEYS, &[])
            && ["attempts_sealed", "attempts_failed", "observed_windows"]
                .iter()
                .all(|key| row[*key].is_u64())
            && [
                "mean_fps",
                "one_percent_low_fps",
                "game_p99_frame_ms",
                "stutter_p99_frame_ms",
            ]
            .iter()
            .all(|key| is_or_null(&row[*key], Value::is_number))
            && [
                "thermal_degraded_windows",
                "cpu_power_limited_windows",
                "gpu_power_limited_windows",
                "peak_cpu_millidegrees",
                "peak_gpu_millidegrees",
            ]
            .iter()
            .all(|key| is_or_null(&row[*key], Value::is_u64))
    })
}

#[path = "final_bundle_allowlist_latency.rs"]
mod latency;
pub(crate) use latency::{action_latency, prefix_cohort};

pub(super) fn identifier(value: &Value) -> bool {
    value == "<ID>" || value.as_u64().is_some()
}

pub(super) fn telemetry_receipts(value: &Value) -> bool {
    const KEYS: &[&str] = &[
        "attempt",
        "pid",
        "start_ticks",
        "uid",
        "frames",
        "source_bound_to_game",
        "dropped_frames",
        "unexplained_gaps",
        "source_healthy",
        "snapshots",
        "source_epochs",
        "frame_seconds",
        "frame_seconds_truncated",
        "competing_targets",
        "clock_alignment_ns",
        "frame_verdict",
    ];
    const DELIVERY: &[&str] = &[
        "delivered_frames",
        "old_epoch_frames",
        "unplaced_rows",
        "replayed_rows",
    ];
    let mut attempts = std::collections::BTreeSet::new();
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            object_fields(row, KEYS, DELIVERY)
                && DELIVERY
                    .iter()
                    .all(|key| row.get(key).is_none_or(Value::is_u64))
                && [
                    "attempt",
                    "frames",
                    "dropped_frames",
                    "unexplained_gaps",
                    "snapshots",
                    "source_epochs",
                    "competing_targets",
                    "clock_alignment_ns",
                ]
                .iter()
                .all(|key| row[*key].is_u64())
                && attempts.insert(row["attempt"].as_u64().unwrap_or(u64::MAX))
                && ["pid", "start_ticks", "uid"]
                    .iter()
                    .all(|key| identifier(&row[*key]))
                && [
                    "source_bound_to_game",
                    "source_healthy",
                    "frame_seconds_truncated",
                ]
                .iter()
                .all(|key| row[*key].is_boolean())
                && row["frame_seconds"].as_array().is_some_and(|a| {
                    let mut previous = None;
                    a.iter().all(|point| {
                        let Some(pair) = point.as_array() else {
                            return false;
                        };
                        let Some((at, duration)) = pair.as_slice().split_first() else {
                            return false;
                        };
                        let (Some(at), Some(duration)) =
                            (at.as_u64(), duration.first().and_then(Value::as_u64))
                        else {
                            return false;
                        };
                        let valid = pair.len() == 2
                            && at > 0
                            && duration > 0
                            && duration <= u64::from(u32::MAX)
                            && previous.is_none_or(|last| at > last);
                        previous = Some(at);
                        valid
                    })
                })
                && ["Eligible", "Ineligible", "Unavailable", "Truncated"]
                    .contains(&row["frame_verdict"].as_str().unwrap_or(""))
        })
    })
}

pub(super) fn completed_processes(value: &Value) -> bool {
    const KEYS: &[&str] = &[
        "slot",
        "pid",
        "start_ticks",
        "uid",
        "started_unix",
        "completed_unix",
    ];
    let mut slots = std::collections::BTreeSet::new();
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            object_fields(row, KEYS, &[])
                && row["slot"].is_u64()
                && ["pid", "start_ticks", "uid"]
                    .iter()
                    .all(|key| identifier(&row[*key]))
                && row["started_unix"].is_u64()
                && row["completed_unix"].is_u64()
                && row["started_unix"]
                    .as_u64()
                    .zip(row["completed_unix"].as_u64())
                    .is_some_and(|(started, completed)| started <= completed)
                && slots.insert(row["slot"].as_u64().unwrap_or(u64::MAX))
        })
    })
}

pub(super) fn child_receipt_attempts_match(row: &Value) -> bool {
    let Some(attempts_value) = row.get("completed_attempts") else {
        return false;
    };
    if attempts_value.is_null() {
        return row.get("completed_processes").is_some_and(Value::is_null)
            && row.get("telemetry_receipts").is_some_and(Value::is_null);
    }
    let Some(attempts) = attempts_value.as_array() else {
        return false;
    };
    let mut slots = std::collections::BTreeSet::new();
    if !attempts
        .iter()
        .all(|slot| slot.as_u64().is_some_and(|slot| slots.insert(slot)))
    {
        return false;
    }
    let rows_belong = |key: &str, index: &str| {
        let Some(value) = row.get(key) else {
            return false;
        };
        if value.is_null() {
            return true;
        }
        value.as_array().is_some_and(|rows| {
            rows.iter().all(|item| {
                item.get(index)
                    .and_then(Value::as_u64)
                    .is_some_and(|slot| slots.contains(&slot))
            })
        })
    };
    rows_belong("completed_processes", "slot") && rows_belong("telemetry_receipts", "attempt")
}

pub(super) fn study_summaries(value: &Value) -> bool {
    const STAGES: &[&str] = &[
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
    ];
    let mut digests = std::collections::BTreeSet::new();
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            object_fields(
                row,
                &["study_sha256", "profile", "stage", "result", "reason"],
                &[],
            ) && row["study_sha256"].as_str().is_some_and(|sha| {
                sha.len() == 64
                    && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                    && digests.insert(sha.to_ascii_lowercase())
            }) && ["cpu", "gpu", "long"].contains(&row["profile"].as_str().unwrap_or(""))
                && STAGES.contains(&row["stage"].as_str().unwrap_or(""))
                && [
                    "qualified",
                    "unqualified",
                    "failed",
                    "deferred_budget",
                    "blocked",
                    "undecided",
                ]
                .contains(&row["result"].as_str().unwrap_or(""))
                && (row["reason"].is_null() || row["reason"] == "EvidenceUnavailable")
        })
    })
}

pub(super) fn action_comparisons(value: &Value) -> bool {
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            let latency = &row["runnable_latency"];
            let result_matches = if latency.is_object() {
                row["status"] == "MeasuredRunnableLatency"
                    && row["pairs"] == latency["pairs"]
                    && row["numeric_verdict"]
                        == match latency["decision"].as_str().unwrap_or("") {
                            "keep" => "improved",
                            "revert" => "regressed",
                            "null" => "no_effect",
                            _ => "inconclusive",
                        }
            } else {
                row["status"] != "MeasuredRunnableLatency"
            };
            object_fields(
                row,
                &[
                    "study",
                    "status",
                    "pairs",
                    "numeric_verdict",
                    "runnable_latency",
                    "study_qualified",
                    "outside_compile",
                ],
                &[],
            ) && row["study"].is_string()
                && (row["status"] == "MeasuredRunnableLatency"
                    || arm_status(row["status"].as_str().unwrap_or("")))
                && is_or_null(&row["pairs"], Value::is_u64)
                && is_or_null(&row["numeric_verdict"], |v| {
                    [
                        "improved",
                        "regressed",
                        "equivalent",
                        "no_useful_effect",
                        "inconclusive",
                        "no_effect",
                    ]
                    .contains(&v.as_str().unwrap_or(""))
                })
                && is_or_null(&row["runnable_latency"], action_latency)
                && result_matches
                && row["study_qualified"].is_boolean()
                && ["NotNamed", "Within", "Starved", "Failed", "Unknown"]
                    .contains(&row["outside_compile"].as_str().unwrap_or(""))
        })
    })
}

fn action_kernel_state(value: &Value) -> bool {
    object_fields(value, &["cpus_allowed", "cgroup", "tasks", "identity"], &[])
        && value["cpus_allowed"].is_string()
        && value["cgroup"].is_string()
        && object_fields(&value["tasks"], &["count"], &[])
        && value["tasks"]["count"].is_u64()
        && value["identity"]
            .as_array()
            .is_some_and(|ids| ids.len() == 2 && ids.iter().all(|id| id == "<ID>"))
}

fn clock_bracket(value: &Value) -> bool {
    value.is_null()
        || (object_fields(
            value,
            &[
                "monotonic_before_ns",
                "boottime_ns",
                "realtime_ns",
                "monotonic_after_ns",
            ],
            &[],
        ) && [
            "monotonic_before_ns",
            "boottime_ns",
            "realtime_ns",
            "monotonic_after_ns",
        ]
        .iter()
        .all(|key| value[*key].is_u64()))
}

fn clock_crossing(value: &Value) -> bool {
    value.is_null()
        || value
            .as_array()
            .is_some_and(|pair| pair.len() == 2 && pair.iter().all(clock_bracket))
}

pub(super) fn action_receipts(value: &Value) -> bool {
    const KEYS: &[&str] = &[
        "transaction",
        "action",
        "pid",
        "start_ticks",
        "uid",
        "original",
        "restored",
        "permitted_unix",
        "applied_unix",
        "settled_unix",
        "applied_clock",
        "settled_clock",
        "measure_from_unix",
        "measure_until_unix",
        "measure_from_clock",
        "measure_until_clock",
        "controller_ended",
        "controller_reason",
        "controller_evidence",
        "peak_tokens",
        "exited",
    ];
    value.as_array().is_some_and(|rows| {
        rows.iter().all(|row| {
            object_fields(row, KEYS, &[])
                && is_or_null(&row["transaction"], Value::is_string)
                && ["CpuAffinityProfile", "CgroupPlacement"]
                    .contains(&row["action"].as_str().unwrap_or(""))
                && ["pid", "start_ticks", "uid"]
                    .iter()
                    .all(|key| identifier(&row[*key]))
                && action_kernel_state(&row["original"])
                && action_kernel_state(&row["restored"])
                && [
                    "permitted_unix",
                    "applied_unix",
                    "settled_unix",
                    "peak_tokens",
                ]
                .iter()
                .all(|key| row[*key].is_u64())
                && clock_bracket(&row["applied_clock"])
                && clock_bracket(&row["settled_clock"])
                && is_or_null(&row["measure_from_unix"], Value::is_u64)
                && is_or_null(&row["measure_until_unix"], Value::is_u64)
                && clock_crossing(&row["measure_from_clock"])
                && clock_crossing(&row["measure_until_clock"])
                && is_or_null(&row["controller_ended"], Value::is_string)
                && (row["controller_reason"].is_null()
                    || row["controller_reason"] == "ControllerReported")
                && (row["controller_evidence"].is_null()
                    || (object_fields(
                        &row["controller_evidence"],
                        &["objective", "outcome", "replays"],
                        &["magnitude_percent"],
                    ) && [
                        "stutter_score",
                        "game_frame_pacing",
                        "game_runnable_latency",
                        "desktop_interactivity",
                        "browser_interactivity",
                        "compile_throughput_with_foreground_protection",
                        "io_latency",
                        "irq_overlap_reduction",
                        "thermal_recovery",
                    ]
                    .contains(
                        &row["controller_evidence"]["objective"]
                            .as_str()
                            .unwrap_or(""),
                    ) && ["improved", "regressed", "inconclusive", "invalid"]
                        .contains(&row["controller_evidence"]["outcome"].as_str().unwrap_or(""))
                        && row["controller_evidence"]["replays"].is_boolean()
                        && is_or_null(
                            &row["controller_evidence"]["magnitude_percent"],
                            Value::is_number,
                        )))
                && row["exited"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().all(|id| id == "<ID>"))
        })
    })
}

#[path = "final_bundle_allowlist_campaign.rs"]
mod campaign;
pub(super) use campaign::{
    advanced_case_projection, crosswalk, diagnosis_oracle, gate_scope, integration_coverage,
};
