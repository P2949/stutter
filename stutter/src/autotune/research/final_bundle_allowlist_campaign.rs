//! Closed schemas for campaign-level nested export records.

use serde_json::Value;

const INTEGRATION_COVERAGE: &str = include_str!("../../../../docs/integration-coverage.json");
const CROSSWALK_COVERAGE: &str = include_str!("../../../../docs/integration-coverage.json");

fn object_fields(value: &Value, required: &[&str], optional: &[&str]) -> bool {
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

fn strings(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|items| items.iter().all(Value::is_string))
}

fn gate_rows(rows: &[Value]) -> bool {
    rows.iter().all(|gate| {
        object_fields(gate, &["gate", "accepted", "blockers"], &["notes"])
            && ["G0", "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9"]
                .contains(&gate["gate"].as_str().unwrap_or(""))
            && gate["accepted"].is_boolean()
            && strings(&gate["blockers"])
            && gate.get("notes").is_none_or(strings)
    })
}

pub(crate) fn gate_scope(value: &Value) -> bool {
    object_fields(
        value,
        &[
            "historical_sealed_evidence",
            "current_host_at_verification",
            "note",
        ],
        &[],
    ) && value["historical_sealed_evidence"]
        .as_array()
        .is_some_and(|rows| gate_rows(rows))
        && value["current_host_at_verification"]
            .as_array()
            .is_some_and(|rows| gate_rows(rows))
        && value["note"]
            == "current-host gates describe deployability today and never rewrite the historical result"
}

pub(crate) fn crosswalk(value: &Value, local: &super::super::super::export::Local) -> bool {
    const ROW_KEYS: &[&str] = &[
        "id",
        "code_anchor",
        "current_grade",
        "source_provenance",
        "host_availability",
        "resident_access",
        "cyberpunk_role",
        "specific_test_or_exclusion",
        "signal_quality",
        "permission",
        "planned_closure",
        "observed_disposition",
        "observed_reason",
        "observed_source_sha256",
        "evidence_digest",
        "next_bug_if_any",
    ];
    const CLOSURES: &[&str] = &[
        "AlreadySatisfied",
        "Observed",
        "Tested",
        "BlockedHardware",
        "BlockedPolicy",
        "ExcludedGameApi",
        "FutureGraduation",
    ];
    let rows = value.get("rows").and_then(Value::as_array);
    let observations: std::collections::BTreeMap<String, String> = rows
        .into_iter()
        .flatten()
        .filter(|row| row["observed_disposition"] == "ObservedInCampaign")
        .filter_map(|row| {
            Some((
                row["id"].as_str()?.to_owned(),
                row["observed_source_sha256"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let expected_rows = crate::autotune::research::crosswalk::build_rows_observed(
        CROSSWALK_COVERAGE,
        &observations,
    )
    .ok()
    .and_then(|rows| serde_json::to_value(rows).ok());
    let expected_rows = expected_rows.as_ref().and_then(Value::as_array);
    object_fields(
        value,
        &[
            "count",
            "planned_closure_counts",
            "observed_in_campaign",
            "by_disposition",
            "rows",
            "note",
        ],
        &[],
    ) && value["count"].as_u64() == Some(34)
        && value["observed_in_campaign"].is_u64()
        && value["planned_closure_counts"]
            .as_object()
            .is_some_and(|counts| {
                counts.keys().all(|key| CLOSURES.contains(&key.as_str()))
                    && counts.values().all(Value::is_u64)
                    && counts.values().filter_map(Value::as_u64).sum::<u64>() == 34
            })
        && value["by_disposition"].as_object().is_some_and(|counts| {
            counts.values().all(Value::is_u64)
                && counts.values().filter_map(Value::as_u64).sum::<u64>() == 34
                && counts.keys().all(|key| {
                    [
                        "ObservedInCampaign:EvidenceVerified",
                        "BlockedHardware:PlannedBlockedByHardware",
                        "BlockedPolicy:PlannedBlockedByPolicy",
                        "ExcludedGameApi:PlannedExclusionTheGameCannotUse",
                        "NotAnObservationRole:PlannedAsNeitherObservedNorTested",
                        "NotObservedInThisCampaign:PlannedAsATestNotAnObservation",
                        "NotObservedInThisCampaign:ProducedSignalAbsentOrBelowItsFloor",
                        "NotObservedInThisCampaign:NoResidentProducerFeedsThisDossier",
                    ]
                    .contains(&key.as_str())
                })
        })
        && rows.is_some_and(|rows| {
            let Some(expected_rows) = expected_rows else {
                return false;
            };
            let ids: std::collections::BTreeSet<_> =
                rows.iter().filter_map(|row| row["id"].as_str()).collect();
            rows.len() == 34
                && expected_rows.len() == 34
                && ids.len() == 34
                && rows.iter().zip(expected_rows).all(|(row, expected)| {
                    let mut expected = expected.clone();
                    super::super::super::export::redact_value(&mut expected, local);
                    object_fields(row, ROW_KEYS, &[])
                        && row == &expected
                        && row["id"]
                            .as_str()
                            .is_some_and(crate::autotune::research::crosswalk::known_id)
                        && [
                            "code_anchor",
                            "current_grade",
                            "source_provenance",
                            "host_availability",
                            "resident_access",
                            "cyberpunk_role",
                            "specific_test_or_exclusion",
                            "signal_quality",
                            "permission",
                            "observed_disposition",
                            "observed_reason",
                            "evidence_digest",
                        ]
                        .iter()
                        .all(|key| row[*key].is_string())
                        && CLOSURES.contains(&row["planned_closure"].as_str().unwrap_or(""))
                        && is_or_null(&row["observed_source_sha256"], Value::is_string)
                        && row["next_bug_if_any"].is_null()
                })
        })
        && value["note"]
            == "planned_closure is the plan's intended role for the dossier, not a result; observed_disposition says whether this campaign supplied evidence for it (only the dossiers named, with their digests, in the campaign's own crosswalk-observations record); a row is never GameBenefitValidated, and only a qualified study below can say a benefit was measured"
}

pub(crate) fn integration_coverage(
    value: &Value,
    local: &super::super::super::export::Local,
) -> bool {
    let Ok(source) = serde_json::from_str::<Value>(INTEGRATION_COVERAGE) else {
        return false;
    };
    let rows = value.get("integrations").and_then(Value::as_array);
    object_fields(
        value,
        &["source_sha", "recorded", "count", "note", "integrations"],
        &[],
    ) && value["source_sha"] == source["source_sha"]
        && value["recorded"] == source["recorded"]
        && value["count"].as_u64() == Some(34)
        && value["note"]
            == "dispositions are the ledger's own; none is a result of this campaign unless a study below qualifies it"
        && rows.is_some_and(|rows| {
            let Some(source_rows) = source["entries"].as_array() else {
                return false;
            };
            let ids: std::collections::BTreeSet<_> =
                rows.iter().filter_map(|row| row["id"].as_str()).collect();
            rows.len() == 34
                && source_rows.len() == 34
                && ids.len() == 34
                && rows.iter().all(|row| {
                    let Some(source_row) = source_rows
                        .iter()
                        .find(|source_row| source_row["id"] == row["id"])
                    else {
                        return false;
                    };
                    let matches_source = [
                        "id",
                        "tools",
                        "authority",
                        "dispositions",
                        "evidence",
                        "runtime_availability",
                        "not_wired",
                    ]
                    .iter()
                    .all(|key| {
                        let mut expected = source_row[*key].clone();
                        super::super::super::export::redact_value(&mut expected, local);
                        row[*key] == expected
                    });
                    object_fields(
                        row,
                        &[
                            "id",
                            "tools",
                            "authority",
                            "dispositions",
                            "evidence",
                            "runtime_availability",
                            "not_wired",
                        ],
                        &[],
                    ) && matches_source
                        && row["id"]
                            .as_str()
                            .is_some_and(crate::autotune::research::crosswalk::known_id)
                        && strings(&row["tools"])
                        && row["authority"].is_string()
                        && row["dispositions"].as_array().is_some_and(|values| {
                            values.iter().all(|value| {
                                [
                                    "CodeComplete",
                                    "FixtureVerified",
                                    "MechanismValidated",
                                    "NotPlannedForVerification",
                                    "RealObserved",
                                    "EvidenceDeferred",
                                ]
                                .contains(&value.as_str().unwrap_or(""))
                            })
                        })
                        && strings(&row["evidence"])
                        && row["runtime_availability"].is_string()
                        && row["not_wired"].is_string()
                })
        })
}

pub(crate) fn diagnosis_oracle(value: &Value) -> bool {
    if value.is_null() {
        return true;
    }
    if value["status"] == "scored" {
        return object_fields(value, &["status", "evaluation"], &[])
            && value["evaluation"].as_object().is_some_and(|_| {
                serde_json::from_value::<crate::autotune::research::oracle_cases::Evaluation>(
                    value["evaluation"].clone(),
                )
                .and_then(serde_json::to_value)
                .is_ok_and(|roundtrip| roundtrip == value["evaluation"])
            });
    }
    object_fields(value, &["status", "reason"], &[])
        && value["status"] == "not_scored"
        && [
            "NoOracleCases",
            "OracleCaseConditionNotShown",
            "OracleCaseExclusionUnsupported",
            "OracleCaseNotReconstructed",
            "OracleCasesInvalid",
            "OracleTruthsNotTheCommittedOnes",
            "OracleCaseWithoutExactlyOneDiagnosis",
            "OracleDiagnosisCapturedBeforeTheTruthWasFrozen",
            "OracleDiagnosisForNoCase",
            "OracleForAnotherCampaign",
            "OracleSchemaUnsupported",
            "OracleCasesInconsistent",
            "OracleUnknownCause",
        ]
        .contains(&value["reason"].as_str().unwrap_or(""))
}

pub(crate) fn advanced_case_projection(
    value: &Value,
    local: &super::super::super::export::Local,
) -> bool {
    const CASES: &[&str] = &[
        "CP-W-GE/CA/C3/EM",
        "CP-VLL-CA/C3",
        "CP-NTSYNC-GE/CA/C3/EM",
        "CP-FSR-NATIVE",
        "CP-FSR-GE",
        "CP-FSR-CA/C3/EM",
        "CP-FG-NATIVE",
        "CP-MLFG-EM",
        "CP-AL2",
        "CP-GAMESCOPE",
        "CP-AUDIO-CA/C3",
        "CP-EM-INPUT",
        "CP-EM-WAYLAND-UI",
        "CP-GE-PAD",
        "CP-GE-FULLSCREEN-FSR",
        "CP-AGS-EM",
        "CP-OPTISCALER-CA/C3",
        "CP-HDR/GE-HDRFORCE/EM-HDR",
        "CP-VRR/CAP",
        "CP-OBS-OVERHEAD",
        "CP-OBS-OVERHEAD/GPU-SAMPLING",
        "CP-OBS-OVERHEAD/DRM-FENCE",
        "CP-OBS-OVERHEAD/KMS-TIMING",
        "CP-OBS-OVERHEAD/PMU",
        "CP-OBS-OVERHEAD/WAYLAND",
    ];
    const SOURCES: &[&str] = &[
        "valve_stable",
        "valve_experimental",
        "cachy_os",
        "cachy_os_v3",
        "ge",
        "em",
    ];
    const FACTORS: &[&str] = &[
        "wine_wayland",
        "vkd3d_low_latency",
        "nt_sync",
        "fsr4",
        "frame_generation",
        "anti_lag2",
        "gamescope",
        "audio_backend",
        "input_backend",
        "hdr",
        "native_upscaler",
        "native_frame_generation",
        "stutter_observation",
        "observe_gpu_sampling",
        "observe_drm_fence",
        "observe_kms_timing",
        "observe_cpu_perf",
    ];
    const CAPABILITIES: &[&str] = &[
        "NoStudyInThisBuild",
        "StudyWithGameReport",
        "StudyWithMonitorRecord",
        "BlockedNoFunctionalWitness",
        "StudyWithBackendWitness",
        "BlockedNoQualifiableBuild",
        "BlockedNoSwitch",
    ];
    const WHY: &[&str] = &[
        "no witness: pointer capture, window behaviour and IME need physical observation",
        "no producer: the presentation probe reads a cooperative client's log and a native game writes none",
        "MissingInputHardware: needs a matching controller; no hardware is bought for it",
        "no witness that the launch path applies Wine fullscreen FSR to this game",
        "no witness that the game uses a compatible AGS API; the flag alone is not support",
        "the tool downloads its components into the prefix at launch, so the build under test cannot be frozen",
        "no software-controllable verified setting; hardware toggles are not forced",
        "no reason recorded",
    ];
    const CATALOG_ONLY: &[(&str, &str)] = &[
        (
            "PROTON_DXVK_LOWLATENCY / PROTON_D7VK_DDRAW",
            "needs D3D9/10/11 or DirectDraw; the game is D3D12",
        ),
        (
            "PROTON_DXVK_SAREK",
            "for older GPUs; not a test of this one",
        ),
        ("ZLUDA", "not in these tools"),
        ("NVIDIA-specific options", "the GPU is AMD"),
        (
            "DXVK_NO_HDR",
            "only a negative control for a proven HDR path",
        ),
    ];
    if !object_fields(value, &["rows", "catalog_only", "note"], &[])
        || value["note"]
            != "a study switches one factor on one Proton build: a row naming several builds is covered only for the build the study ran; a backend witness shows the backend in use, not that the feature works or helps"
    {
        return false;
    }
    let Some(rows) = value["rows"].as_array() else {
        return false;
    };
    let expected = crate::autotune::research::crosswalk::advanced_cases::matrix(&[], &Value::Null);
    let Some(expected_rows) = expected["rows"].as_array() else {
        return false;
    };
    if rows.len() != CASES.len()
        || expected_rows.len() != CASES.len()
        || !rows
            .iter()
            .zip(expected_rows)
            .enumerate()
            .all(|(index, (row, expected))| {
                let mut expected = expected.clone();
                super::super::super::export::redact_value(&mut expected, local);
                object_fields(
                    row,
                    &[
                        "builds_studied",
                        "builds_not_studied",
                        "cases",
                        "factor",
                        "capability",
                        "why",
                        "campaign_studies",
                    ],
                    &[],
                ) && ["cases", "factor", "capability", "why"]
                    .iter()
                    .all(|key| row[*key] == expected[*key])
                    && row["cases"] == CASES[index]
                    && is_or_null(&row["factor"], |factor| {
                        FACTORS.contains(&factor.as_str().unwrap_or(""))
                    })
                    && CAPABILITIES.contains(&row["capability"].as_str().unwrap_or(""))
                    && is_or_null(&row["why"], |why| WHY.contains(&why.as_str().unwrap_or("")))
                    && (row["factor"].is_null() == !row["why"].is_null())
                    && ["builds_studied", "builds_not_studied"].iter().all(|key| {
                        row[*key].as_array().is_some_and(|items| {
                            items
                                .iter()
                                .all(|source| SOURCES.contains(&source.as_str().unwrap_or("")))
                        })
                    })
                    && row["campaign_studies"].as_array().is_some_and(|studies| {
                        let mut study_ids = std::collections::BTreeSet::new();
                        let mut studied_sources = std::collections::BTreeSet::new();
                        let Some(applicable) = expected["builds_not_studied"].as_array() else {
                            return false;
                        };
                        studies.iter().all(|study| {
                            study["study_sha256"]
                                .as_str()
                                .is_some_and(|digest| study_ids.insert(digest.to_owned()))
                                && (study["build"].is_null()
                                    || (applicable.contains(&study["build"]) && {
                                        studied_sources.insert(
                                            study["build"].as_str().unwrap_or("").to_owned(),
                                        );
                                        true
                                    }))
                        }) && {
                            let studied: Vec<Value> = applicable
                                .iter()
                                .filter(|source| {
                                    studied_sources.contains(source.as_str().unwrap_or(""))
                                })
                                .cloned()
                                .collect();
                            let unstudied: Vec<Value> = applicable
                                .iter()
                                .filter(|source| {
                                    !studied_sources.contains(source.as_str().unwrap_or(""))
                                })
                                .cloned()
                                .collect();
                            row["builds_studied"] == Value::Array(studied)
                                && row["builds_not_studied"] == Value::Array(unstudied)
                        }
                    })
                    && row["campaign_studies"].as_array().is_some_and(|studies| {
                        studies.iter().all(|study| {
                            object_fields(
                                study,
                                &["build", "study_sha256", "result", "reason"],
                                &[],
                            ) && is_or_null(&study["build"], |build| {
                                SOURCES.contains(&build.as_str().unwrap_or(""))
                            }) && study["study_sha256"].as_str().is_some_and(|sha| {
                                sha.len() == 64 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
                            }) && [
                                "qualified",
                                "unqualified",
                                "failed",
                                "deferred_budget",
                                "blocked",
                                "undecided",
                            ]
                            .contains(&study["result"].as_str().unwrap_or(""))
                                && is_or_null(&study["reason"], |reason| {
                                    reason == "EvidenceUnavailable"
                                })
                        })
                    })
            })
    {
        return false;
    }
    value["catalog_only"].as_array().is_some_and(|rows| {
        rows.len() == 5
            && rows.iter().enumerate().all(|(index, row)| {
                object_fields(row, &["cell", "disposition", "why"], &[])
                    && row["cell"] == CATALOG_ONLY[index].0
                    && row["disposition"] == "NotApplicable"
                    && row["why"] == CATALOG_ONLY[index].1
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coverage_projection() -> Value {
        let source: Value = serde_json::from_str(INTEGRATION_COVERAGE).unwrap();
        let integrations = source["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "id": entry["id"],
                    "tools": entry["tools"],
                    "authority": entry["authority"],
                    "dispositions": entry["dispositions"],
                    "evidence": entry["evidence"],
                    "runtime_availability": entry["runtime_availability"],
                    "not_wired": entry["not_wired"],
                })
            })
            .collect::<Vec<_>>();
        serde_json::json!({
            "source_sha": source["source_sha"],
            "recorded": source["recorded"],
            "count": integrations.len(),
            "note": "dispositions are the ledger's own; none is a result of this campaign unless a study below qualifies it",
            "integrations": integrations,
        })
    }

    #[test]
    fn integration_coverage_projection_rejects_digest_consistent_text_substitution() {
        let local = super::super::super::super::export::Local {
            user: "playerone".into(),
            host: "gamingbox".into(),
        };
        let source = coverage_projection();
        assert!(integration_coverage(&source, &local));
        let generated = crate::autotune::research::final_bundle::integration_matrix();
        let mut redacted = generated.clone();
        super::super::super::super::export::redact_value(&mut redacted, &local);
        assert!(integration_coverage(&redacted, &local), "{redacted:#}");

        let mut substituted = redacted;
        substituted["integrations"][0]["authority"] = "all mutations allowed".into();
        assert!(!integration_coverage(&substituted, &local));

        let mut wrong_provenance = source;
        wrong_provenance["source_sha"] = "0".repeat(40).into();
        assert!(!integration_coverage(&wrong_provenance, &local));
    }
}
