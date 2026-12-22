//! The semantic joins a final bundle must satisfy beyond hash consistency. A manifest proves the files are the ones that
//! were written; it does not prove that a gate list names each gate once, that an accepted gate states no blocker, that the
//! terminal verdict agrees with the gates it summarizes, or that every child row belongs to exactly one planned study. A
//! bundle assembled (or edited and re-hashed) with such a contradiction is refused with a typed reason.

use std::collections::BTreeSet;

use serde_json::Value;

const GATES: [&str; 10] = ["G0", "G1", "G2", "G3", "G4", "G5", "G6", "G7", "G8", "G9"];

fn flag(verdict: &Value, field: &str) -> Result<bool, &'static str> {
    verdict
        .get(field)
        .and_then(Value::as_bool)
        .ok_or("BundleVerdictFieldMissing")
}

/// The recorded verdict must be internally consistent: exactly one verdict for each of G0-G9, an accepted gate with no
/// blocker and a rejected one with at least one, `final_gate_qualified` exactly the conjunction of its inputs, and the
/// disposition the one that conjunction and the health state imply.
pub(crate) fn verdict(verdict: &Value) -> Result<(), &'static str> {
    let gates = verdict
        .get("gates")
        .and_then(Value::as_array)
        .ok_or("BundleVerdictFieldMissing")?;
    let mut seen = BTreeSet::new();
    let mut all_accepted = true;
    let mut health_incident = false;
    for gate in gates {
        let name = gate
            .get("gate")
            .and_then(Value::as_str)
            .ok_or("BundleGateMalformed")?;
        if !GATES.contains(&name) || !seen.insert(name) {
            return Err("BundleGateDuplicateOrUnknown");
        }
        let accepted = gate
            .get("accepted")
            .and_then(Value::as_bool)
            .ok_or("BundleGateMalformed")?;
        let blockers = gate
            .get("blockers")
            .and_then(Value::as_array)
            .ok_or("BundleGateMalformed")?;
        if accepted != blockers.is_empty() {
            return Err("BundleGateBlockerContradiction");
        }
        health_incident |= blockers
            .iter()
            .any(|blocker| blocker.as_str() == Some("GpuHealthIncident"));
        all_accepted &= accepted;
    }
    if seen.len() != GATES.len() {
        return Err("BundleGateMissing");
    }
    let final_gate_qualified = flag(verdict, "final_gate_qualified")?;
    let facts = [
        "reconstruction_passed",
        "raw_files_verified",
        "loaded_runtime_qualified",
        "child_studies_qualified",
        "child_reports_verified",
        "restoration_verified",
    ]
    .iter()
    .map(|field| flag(verdict, field))
    .collect::<Result<Vec<_>, _>>()?;
    let facts_hold = facts.iter().all(|fact| *fact);
    // A health incident is a blocker on a gate and also forbids a qualified result outright.
    if final_gate_qualified != (facts_hold && all_accepted && !health_incident) {
        return Err("BundleVerdictContradictsGates");
    }
    let disposition = verdict
        .get("disposition")
        .and_then(Value::as_str)
        .ok_or("BundleVerdictFieldMissing")?;
    let expected = if health_incident {
        "AbortedHealth"
    } else if final_gate_qualified {
        "Qualified"
    } else if facts[0] && facts[1] {
        "PartiallyQualified"
    } else {
        "Unverified"
    };
    if disposition != expected {
        return Err("BundleDispositionContradictsVerdict");
    }
    Ok(())
}

/// The planned studies are unique, and every child row names exactly one of them.
pub(crate) fn studies(response: &Value) -> Result<(), &'static str> {
    let planned: Vec<&str> = response
        .get("child_studies")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|study| study.get("study_sha256").and_then(Value::as_str))
                .collect()
        })
        .unwrap_or_default();
    let declared = response
        .get("child_studies")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    if planned.len() != declared || planned.iter().collect::<BTreeSet<_>>().len() != declared {
        return Err("BundleStudyDuplicateOrUnidentified");
    }
    let mut named = BTreeSet::new();
    for child in response
        .pointer("/child_reports/children")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let name = child
            .get("study")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or("BundleChildUnidentified")?;
        if !named.insert(name) {
            return Err("BundleChildDuplicate");
        }
        if planned
            .iter()
            .filter(|digest| super::names_study(name, digest))
            .count()
            != 1
        {
            return Err("BundleChildWithoutOneStudy");
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "final_bundle_semantics_tests.rs"]
mod tests;
