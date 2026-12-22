use serde_json::{Value, json};

use super::{
    super::{
        tests::{gates, response, typed_report},
        write,
    },
    *,
};

fn verdict_of(response: &Value) -> Value {
    response["verdict"].clone()
}

fn qualified() -> Value {
    let mut verdict = verdict_of(&response());
    for field in [
        "reconstruction_passed",
        "raw_files_verified",
        "loaded_runtime_qualified",
        "child_studies_qualified",
        "child_reports_verified",
        "restoration_verified",
        "final_gate_qualified",
    ] {
        verdict[field] = json!(true);
    }
    verdict["disposition"] = json!("Qualified");
    verdict["gates"] = (0..10)
        .map(|n| json!({"gate": format!("G{n}"), "accepted": true, "blockers": []}))
        .collect();
    verdict
}

#[test]
fn a_consistent_open_and_a_consistent_qualified_verdict_both_pass() {
    assert_eq!(verdict(&verdict_of(&response())), Ok(()));
    assert_eq!(verdict(&qualified()), Ok(()));
    let _ = gates();
}

#[test]
fn gates_must_be_each_of_g0_to_g9_exactly_once() {
    let mut missing = qualified();
    missing["gates"].as_array_mut().unwrap().pop();
    assert_eq!(verdict(&missing), Err("BundleGateMissing"));
    let mut duplicate = qualified();
    duplicate["gates"][9] = duplicate["gates"][0].clone();
    assert_eq!(verdict(&duplicate), Err("BundleGateDuplicateOrUnknown"));
    let mut unknown = qualified();
    unknown["gates"][3]["gate"] = json!("G10");
    assert_eq!(verdict(&unknown), Err("BundleGateDuplicateOrUnknown"));
    let mut none = qualified();
    none["gates"] = json!([]);
    assert_eq!(verdict(&none), Err("BundleGateMissing"));
}

#[test]
fn an_accepted_gate_states_no_blocker_and_a_rejected_one_states_one() {
    let mut contradicted = qualified();
    contradicted["gates"][6]["blockers"] = json!(["FaultMatrixAbsent"]);
    assert_eq!(
        verdict(&contradicted),
        Err("BundleGateBlockerContradiction")
    );
    let mut silent = verdict_of(&response());
    silent["gates"][2]["blockers"] = json!([]);
    assert_eq!(verdict(&silent), Err("BundleGateBlockerContradiction"));
}

#[test]
fn the_terminal_verdict_must_agree_with_the_gates_and_facts_it_summarizes() {
    // Qualified while a gate is open, though every hash would still match once re-sealed.
    let mut overclaim = qualified();
    overclaim["gates"][6] =
        json!({"gate": "G6", "accepted": false, "blockers": ["FaultMatrixAbsent"]});
    assert_eq!(verdict(&overclaim), Err("BundleVerdictContradictsGates"));
    // Every gate accepted but a study-backed fact missing: still not qualified.
    let mut fact = qualified();
    fact["restoration_verified"] = json!(false);
    assert_eq!(verdict(&fact), Err("BundleVerdictContradictsGates"));
    // The flag says unqualified though everything holds.
    let mut underclaim = qualified();
    underclaim["final_gate_qualified"] = json!(false);
    assert_eq!(verdict(&underclaim), Err("BundleVerdictContradictsGates"));
    // The disposition must be the one the flag implies.
    let mut label = qualified();
    label["disposition"] = json!("PartiallyQualified");
    assert_eq!(verdict(&label), Err("BundleDispositionContradictsVerdict"));
    let mut open = verdict_of(&response());
    open["disposition"] = json!("Qualified");
    assert_eq!(verdict(&open), Err("BundleDispositionContradictsVerdict"));
    // A GPU health incident cannot sit under a qualified result.
    let mut health = qualified();
    health["gates"][4] =
        json!({"gate": "G4", "accepted": false, "blockers": ["GpuHealthIncident"]});
    assert_eq!(verdict(&health), Err("BundleVerdictContradictsGates"));
    let mut aborted = verdict_of(&response());
    aborted["gates"][4]["blockers"] = json!(["GpuHealthIncident"]);
    aborted["disposition"] = json!("AbortedHealth");
    assert_eq!(verdict(&aborted), Ok(()));
}

#[test]
fn planned_studies_are_unique_and_each_child_row_names_exactly_one() {
    assert_eq!(studies(&response()), Ok(()));
    let mut duplicate = response();
    duplicate["child_studies"][1]["study_sha256"] =
        duplicate["child_studies"][0]["study_sha256"].clone();
    assert_eq!(
        studies(&duplicate),
        Err("BundleStudyDuplicateOrUnidentified")
    );
    let mut anonymous = response();
    anonymous["child_studies"][0]
        .as_object_mut()
        .unwrap()
        .remove("study_sha256");
    assert_eq!(
        studies(&anonymous),
        Err("BundleStudyDuplicateOrUnidentified")
    );
    let child = |name: &str| json!({"study": name});
    let mut repeated = response();
    repeated["child_reports"] =
        json!({"children": [child("1111111111111111"), child("1111111111111111")]});
    assert_eq!(studies(&repeated), Err("BundleChildDuplicate"));
    let mut foreign = response();
    foreign["child_reports"] = json!({"children": [child("9999999999999999")]});
    assert_eq!(studies(&foreign), Err("BundleChildWithoutOneStudy"));
    // A shorter prefix is no name even when only one study begins with it: the report would join nothing to it.
    for short in ["1", "11111111", "111111111111111"] {
        let mut abbreviated = response();
        abbreviated["child_reports"] = json!({"children": [child(short)]});
        assert_eq!(
            studies(&abbreviated),
            Err("BundleChildWithoutOneStudy"),
            "{short}"
        );
    }
    let mut unnamed = response();
    unnamed["child_reports"] = json!({"children": [child("")]});
    assert_eq!(studies(&unnamed), Err("BundleChildUnidentified"));
    let mut fine = response();
    fine["child_reports"] =
        json!({"children": [child("1111111111111111"), child("2222222222222222")]});
    assert_eq!(studies(&fine), Ok(()));
}

#[test]
fn a_semantically_tampered_bundle_is_refused_even_when_it_would_hash_consistently() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let handle = std::fs::File::open(dir.path()).unwrap();
    let mut forged = response();
    forged["verdict"]["disposition"] = json!("Qualified");
    let error = write(&handle, &typed_report(), &forged)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("BundleDispositionContradictsVerdict"),
        "{error}"
    );
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing was written"
    );
}
