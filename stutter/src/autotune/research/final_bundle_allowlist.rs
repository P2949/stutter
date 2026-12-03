//! What a redacted copy may still name (PLAN 5, report gate). Redaction replaces what is known to be private; this is
//! the other half, a closed list of what may remain, so an unknown kind of local name refuses the copy instead of
//! leaving it. An absolute path may only lie under a system root that names no user, and a key of a JSON object is a
//! plain schema word, never data.

use serde_json::Value;

/// The first component of the absolute paths a copy may keep: the Nix store and kernel interfaces name no one.
const SYSTEM_ROOTS: [&str; 7] = ["nix", "proc", "sys", "dev", "usr", "etc", "run"];

/// A path starts after whitespace, a quote, `=`, `(` or `[`, so a URL's slashes and `a/b` are not paths.
fn starts_path(before: Option<char>) -> bool {
    before.is_none_or(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '=' | '(' | '['))
}

/// Whether `text` holds an absolute path outside the system roots.
pub fn unlisted_path(text: &str) -> bool {
    text.char_indices().any(|(at, c)| {
        if c != '/' || !starts_path(text[..at].chars().next_back()) {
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
const FILES: [&str; 11] = [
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

/// The top-level keys each fixed-shape bundle file may hold; `None` for a name with no fixed shape.
pub fn schema_keys(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "crosswalk-34.json" => &["crosswalk_34", "gate_scope"],
        "capability-matrix.json" => &[
            "advanced_cases_3_2",
            "child_studies",
            "effective_graphics",
            "feature_dispositions",
            "integration_coverage",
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
        "excluded-and-blocked.json" => &["studies"],
        "source-integrity.json" => &[
            "child_reports",
            "children_missing",
            "intent_sha256",
            "loaded_runtime_qualified",
            "raw_files_verified",
            "raw_native_files",
        ],
        "restore-proof.json" => &["basis", "restoration_verified"],
        // The flat campaign report, `ResearchReportV1`; the two optional keys appear only when it carries them.
        "report.json" => &[
            "arms",
            "attempts_completed",
            "attempts_scheduled",
            "attempts_sealed",
            "control",
            "intent_sha256",
            "primary_metric",
            "schema_version",
            "treatment",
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
    serde_json::from_value::<super::super::super::report::ResearchReportV1>(value.clone())
        .ok()
        .and_then(|report| serde_json::to_value(report).ok())
        .is_some_and(|again| &again == value)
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
mod tests {
    use super::*;

    #[test]
    fn only_system_roots_may_remain_as_absolute_paths() {
        for kept in [
            "ran /nix/store/abc-proton/files ok",
            "\"/proc/self/stat\"",
            "https://example.org/a/b and/or 3/4 N/A",
            "<HOME>/summary.json /<HOME>",
        ] {
            assert!(!unlisted_path(kept), "{kept}");
        }
        for refused in [
            "\"/mnt/games/steam/steamapps\"",
            "path=/srv/data/x",
            "(/opt/private/tool)",
            "/data",
        ] {
            assert!(unlisted_path(refused), "{refused}");
        }
    }

    #[test]
    fn only_the_files_the_bundle_defines_are_copied_and_no_path_climbs() {
        assert!(listed_file("report.json") && !listed_file("notes.json"));
        for climbing in ["see ../secret", "<HOME>/a/../b", "\"../x\"", "a/.."] {
            assert!(parent_component(climbing), "{climbing}");
        }
        for fine in ["wait... what", "a..b", "1..10 frames", "https://x.org/a/b"] {
            assert!(!parent_component(fine), "{fine}");
        }
    }

    #[test]
    fn the_verify_result_schema_is_exactly_the_verdicts_own_fields() {
        let verdict = crate::autotune::research::verdict::Verdict {
            reconstruction_passed: true,
            raw_files_verified: true,
            loaded_runtime_qualified: true,
            child_studies_qualified: true,
            child_reports_verified: true,
            restoration_verified: true,
            final_gate_qualified: true,
            historical_evidence_qualified: true,
            qualification_scope: "QualifiedEndToEnd",
            historical_notes: Vec::new(),
            disposition: "Qualified",
            gates: Vec::new(),
        };
        let value = serde_json::to_value(&verdict).unwrap();
        let mut written: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        written.sort_unstable();
        let mut listed = schema_keys("verify-result.json").unwrap().to_vec();
        listed.sort_unstable();
        assert_eq!(written, listed);
    }

    #[test]
    fn the_report_schema_is_the_report_structs_own_keys() {
        let report = crate::autotune::research::report::ResearchReportV1 {
            schema_version: 1,
            intent_sha256: String::new(),
            attempts_scheduled: 0,
            attempts_sealed: 0,
            attempts_completed: 0,
            control: crate::autotune::research::ProtonSource::ValveStable,
            arms: Vec::new(),
            treatment: None,
            primary_metric: None,
        };
        let value = serde_json::to_value(&report).unwrap();
        let listed = schema_keys("report.json").unwrap();
        let written: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        // Every key written is listed, and the only listed keys not written are the two optional ones.
        assert!(written.iter().all(|key| listed.contains(key)));
        let mut absent: Vec<&&str> = listed.iter().filter(|key| !written.contains(key)).collect();
        absent.sort_unstable();
        assert_eq!(absent, [&"primary_metric", &"treatment"]);
    }

    #[test]
    fn keys_are_schema_words_not_data() {
        assert!(keys_are_words(&serde_json::json!({"a_b": [{"c-d": 1}]})));
        assert!(!keys_are_words(&serde_json::json!({"x": {"/home/me": 1}})));
        assert!(!keys_are_words(
            &serde_json::json!({"76561198000000001 played": 1})
        ));
    }
}
