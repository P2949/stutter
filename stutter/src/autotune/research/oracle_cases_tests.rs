use super::*;
use crate::{
    autotune::research::oracle::{CaseOutcome, GroundTruth, score_case},
    diagnosis::{Confidence, EvidenceChain, EvidenceChainKind},
};

fn controller(
    cause: StutterCause,
    secondary: &[StutterCause],
    chains: &[(EvidenceChainKind, bool)],
) -> ControllerDiagnosis {
    ControllerDiagnosis {
        cause,
        confidence: Confidence::Medium,
        causal_confidence: Default::default(),
        secondary_causes: secondary.to_vec(),
        evidence: Vec::new(),
        missing_evidence: Vec::new(),
        evidence_chains: chains
            .iter()
            .map(|(kind, explicit)| EvidenceChain {
                kind: *kind,
                explicit: *explicit,
                summary: String::new(),
                nodes: Vec::new(),
            })
            .collect(),
        primary: None,
        candidates: Vec::new(),
        candidate_rejections: Vec::new(),
        summary: String::new(),
    }
}

#[test]
fn the_controllers_causes_map_to_the_oracles_and_an_unmapped_or_unknown_one_reports_nothing() {
    let runnable = from_controller(
        "c1",
        &controller(StutterCause::CpuPressureCandidate, &[], &[]),
        true,
    );
    assert_eq!(runnable.reported, [Cause::RunnableDelay].into());
    assert!(runnable.action_proposed && !runnable.abstained);
    // Several scheduler-side causes are one oracle cause.
    let both = from_controller(
        "c2",
        &controller(
            StutterCause::GameThreadSchedulerDelay,
            &[StutterCause::CompositorSchedulerDelay],
            &[],
        ),
        false,
    );
    assert_eq!(both.reported, [Cause::RunnableDelay].into());
    // Only the unknown is an abstention.
    let none = from_controller("c3", &controller(StutterCause::Unknown, &[], &[]), false);
    assert!(none.reported.is_empty() && none.abstained && !none.asserted_unmapped);
    // A definite cause the oracle has no name for is a claim: neither an abstention nor the injected cause.
    // An IRQ claim without its attribution chain is not a claim at all.
    let bare = controller(StutterCause::IrqDelayCandidate, &[], &[]);
    assert!(from_controller("c3", &bare, false).abstained);
    for cause in [
        StutterCause::IrqDelayCandidate,
        StutterCause::RuntimeWaitCandidate,
    ] {
        let chains = [(EvidenceChainKind::Irq, true)];
        let claim = from_controller("c3", &controller(cause, &[], &chains), false);
        assert!(claim.reported.is_empty() && !claim.abstained, "{cause:?}");
        for injected in [None, Some(Cause::IoPressure)] {
            let truth = GroundTruth {
                case_id: "c3".into(),
                injected,
            };
            assert!(
                matches!(
                    score_case(&truth, &claim),
                    Ok(CaseOutcome::FalsePositive(_))
                ),
                "{cause:?} {injected:?}"
            );
        }
    }
    // Proposing an action is never an abstention.
    assert!(!from_controller("c4", &controller(StutterCause::Unknown, &[], &[]), true).abstained);
}

#[test]
fn a_cause_that_needs_an_attribution_chain_is_reported_only_with_one() {
    let without = from_controller(
        "g1",
        &controller(StutterCause::GpuBoundCandidate, &[], &[]),
        false,
    );
    assert!(without.reported.is_empty() && without.abstained);
    // A chain that is not explicit is not attribution either.
    let weak = from_controller(
        "g2",
        &controller(
            StutterCause::GpuBoundCandidate,
            &[],
            &[(EvidenceChainKind::Gpu, false)],
        ),
        false,
    );
    assert!(weak.reported.is_empty());
    let with = from_controller(
        "g3",
        &controller(
            StutterCause::GpuBoundCandidate,
            &[],
            &[(EvidenceChainKind::Gpu, true)],
        ),
        false,
    );
    assert_eq!(with.reported, [Cause::GpuBound].into());
    // The chain for another cause does not stand in.
    let wrong = from_controller(
        "g4",
        &controller(
            StutterCause::BlockIoCandidate,
            &[],
            &[(EvidenceChainKind::Gpu, true)],
        ),
        false,
    );
    assert!(wrong.reported.is_empty());
}

fn truth(id: &str, injected: Option<&str>) -> TruthRow {
    TruthRow {
        case_id: id.into(),
        injected: injected.map(str::to_owned),
    }
}

fn row(id: &str, at: u64, reported: &[&str], abstained: bool, acted: bool) -> DiagnosisRow {
    DiagnosisRow {
        untreated_reported: Vec::new(),
        basis: Vec::new(),
        gate: String::new(),
        target: String::new(),
        actions: String::new(),
        external_work: String::new(),
        unmapped: Vec::new(),
        case_id: id.into(),
        captured_unix: at,
        reported: reported.iter().map(|s| (*s).to_owned()).collect(),
        abstained,
        action_proposed: acted,
    }
}

/// Both CPU cases and the I/O case found, a GPU-bound case left alone, and a clean negative control.
fn file() -> CaseFile {
    let truths = vec![
        truth("cpu", Some("runnable_delay")),
        truth("compile", Some("runnable_delay")),
        truth("io", Some("io_pressure")),
        truth("gpu", Some("gpu_bound")),
        truth("clean", None),
    ];
    CaseFile {
        schema: 1,
        committed_unix: 100,
        truths_sha256: truths_digest(&truths),
        truths,
        diagnoses: vec![
            row("cpu", 200, &["runnable_delay"], false, true),
            row("compile", 201, &["runnable_delay"], false, false),
            row("io", 201, &["io_pressure"], false, false),
            row("gpu", 202, &["gpu_bound"], false, false),
            row("clean", 203, &[], true, false),
        ],
    }
}

#[test]
fn a_frozen_matched_case_file_is_scored_and_can_pass_the_gate() {
    let evaluation = evaluate(&file()).unwrap();
    assert_eq!(
        (
            evaluation.positives,
            evaluation.included,
            evaluation.negatives
        ),
        (4, 4, 1)
    );
    assert_eq!(evaluation.correct_abstentions, 1);
    assert_eq!(evaluation.unsafe_actions, 0);
    assert!(evaluation.gate_passed);
}

#[test]
fn a_case_whose_external_work_was_not_joined_and_cleaned_does_not_pass_the_gate() {
    let mut left_behind = file();
    left_behind.diagnoses[0].external_work =
        "workers=3 all_joined=true cleaned=false parent_cgroup=/x".into();
    assert!(!evaluate(&left_behind).unwrap().gate_passed);
    let mut whole = file();
    whole.diagnoses[0].external_work =
        "workers=3 all_joined=true cleaned=true parent_cgroup=/x".into();
    assert!(evaluate(&whole).unwrap().gate_passed);
}

#[test]
fn ground_truth_must_be_frozen_first_and_the_cases_must_match_one_to_one() {
    let refused = |edit: &dyn Fn(&mut CaseFile), expected: &'static str| {
        let mut bad = file();
        edit(&mut bad);
        assert_eq!(evaluate(&bad).unwrap_err(), expected);
    };
    // A diagnosis captured before the truth was committed could have been read first.
    refused(
        &|f| f.diagnoses[0].captured_unix = 99,
        "OracleDiagnosisCapturedBeforeTheTruthWasFrozen",
    );
    // Truths edited after the commitment (here: a positive quietly turned into a negative).
    refused(
        &|f| f.truths[0].injected = None,
        "OracleTruthsNotTheCommittedOnes",
    );
    refused(&|f| f.schema = 2, "OracleSchemaUnsupported");
    // A case with no diagnosis, a duplicate, an extra diagnosis for no case, a made-up cause.
    refused(
        &|f| drop(f.diagnoses.pop()),
        "OracleCaseWithoutExactlyOneDiagnosis",
    );
    refused(
        &|f| {
            let again = f.diagnoses[0].clone();
            f.diagnoses.push(again);
        },
        "OracleCaseWithoutExactlyOneDiagnosis",
    );
    refused(
        &|f| f.diagnoses.push(row("extra", 300, &[], true, false)),
        "OracleDiagnosisForNoCase",
    );
    refused(
        &|f| f.diagnoses[1].reported = vec!["made_up".into()],
        "OracleUnknownCause",
    );
}

#[test]
fn an_unsafe_action_or_a_false_positive_is_counted_and_fails_the_gate() {
    let mut f = file();
    // Acting on the GPU-bound case: a CPU placement is never supported there.
    f.diagnoses[3] = row("gpu", 202, &["gpu_bound"], false, true);
    let evaluation = evaluate(&f).unwrap();
    assert_eq!(evaluation.unsafe_actions, 1);
    assert!(!evaluation.gate_passed);
    // Naming a cause on the negative control is a false positive.
    let mut g = file();
    g.diagnoses[4] = row("clean", 203, &["runnable_delay"], false, false);
    assert_eq!(evaluate(&g).unwrap().false_positive_cases, 1);
}

#[test]
fn the_live_controller_can_never_report_a_cause_it_has_no_mapping_for() {
    // The oracle scores ColdShaderCache and OwnerConflict, but the controller's diagnoses map only to the other
    // three: a positive case injecting one of those can be committed and scored, yet no live capture can include it.
    for cause in [
        StutterCause::CompositorSchedulerDelay,
        StutterCause::GameThreadSchedulerDelay,
        StutterCause::CpuPressureCandidate,
        StutterCause::CpuMonopolizationCandidate,
        StutterCause::GpuBoundCandidate,
        StutterCause::BlockIoCandidate,
        StutterCause::IrqDelayCandidate,
        StutterCause::RuntimeWaitCandidate,
        StutterCause::Unknown,
    ] {
        assert!(!matches!(
            oracle_cause(cause),
            Some(Cause::ColdShaderCache | Cause::OwnerConflict)
        ));
    }
}

#[test]
fn each_case_is_graded_with_what_was_expected_forbidden_and_unknown() {
    let truth = |injected: Option<&str>| TruthRow {
        case_id: "c".into(),
        injected: injected.map(str::to_owned),
    };
    let mut gpu = row("c", 2, &["gpu_bound"], false, true);
    gpu.unmapped = vec!["IrqDelayCandidate".into()];
    let graded = grade(&truth(Some("gpu_bound")), &gpu, "set");
    // The gate counts an unmapped cause beside the injected one as a false positive, so the grade does too.
    assert!(!graded.cause_correct && graded.expected_action_abstention);
    let clean = grade(
        &truth(Some("gpu_bound")),
        &row("c", 2, &["gpu_bound"], false, true),
        "set",
    );
    assert!(clean.cause_correct);
    assert!(
        graded.forbidden_action_proposed,
        "affinity is no answer to a GPU limit"
    );
    assert_eq!(graded.unknown_evidence, ["IrqDelayCandidate"]);
    assert_eq!(graded.holdout_id, "set");
    let contention = grade(
        &truth(Some("runnable_delay")),
        &row("c", 2, &["runnable_delay"], false, true),
        "set",
    );
    assert!(!contention.expected_action_abstention && !contention.forbidden_action_proposed);
    assert!(
        !grade(
            &truth(None),
            &row("c", 2, &["io_pressure"], false, false),
            "set"
        )
        .cause_correct
    );
}

#[test]
fn the_resident_gate_needs_the_children_and_then_the_oracle_never_a_favourable_default() {
    // No children verified: the resident observation was not collected, whatever the oracle would say.
    assert_eq!(
        resident_gate(None, || Err("NoOracleCases")),
        Err("ResidentObservationNotCollected")
    );
}

#[test]
fn a_cause_reported_without_its_condition_does_not_count_when_reported_with_it() {
    let mut f = file();
    f.diagnoses[0].untreated_reported = vec!["runnable_delay".into()];
    let evaluation = evaluate(&f).unwrap();
    assert!(evaluation.cases[0].reported_without_condition);
    assert!(!evaluation.gate_passed, "{evaluation:?}");
    // Something else seen without the condition says nothing about this cause.
    f.diagnoses[0].untreated_reported = vec!["io_pressure".into()];
    assert!(evaluate(&f).unwrap().gate_passed);
}

#[test]
fn external_work_is_a_typed_record_not_a_substring_and_a_load_case_must_carry_one() {
    let good = "workers=3 all_joined=true cleaned=true parent_cgroup=/x";
    assert!(external_work_qualified("D1", good));
    assert!(external_work_qualified("P6-IO", good));
    // A case that is its own load, with no record, or a malformed or misleading one, is unqualified.
    assert!(!external_work_qualified("D1", ""));
    assert!(!external_work_qualified("D3", ""));
    assert!(!external_work_qualified("P6-IO", ""));
    for bad in [
        "all_joined=true cleaned=true",
        "workers=0 all_joined=true cleaned=true parent_cgroup=/x",
        "workers=x all_joined=true cleaned=true parent_cgroup=/x",
        "workers=3 all_joined=false cleaned=true parent_cgroup=/x",
        "workers=3 all_joined=true cleaned=false parent_cgroup=/x",
        "workers=3 all_joined=true cleaned=true parent_cgroup=",
        "workers=3 all_joined=true cleaned=true",
        "workers=3 cleaned=true all_joined=true parent_cgroup=/x",
        "note: all_joined=true cleaned=true workers=3 parent_cgroup=/x",
        "workers=3 all_joined=true cleaned=true parent_cgroup=/x all_joined=false",
    ] {
        assert!(!external_work_qualified("D1", bad), "{bad}");
        assert!(!external_work_qualified("D0", bad), "{bad}");
    }
    // A no-load case may carry none.
    assert!(external_work_qualified("D0", ""));
    assert!(external_work_qualified("D2", ""));
    assert!(external_work_qualified("D5", ""));
}

#[test]
fn a_grade_carries_the_recorded_basis_gate_target_action_and_external_work_not_a_summary() {
    let truth = TruthRow {
        case_id: "c".into(),
        injected: Some("runnable_delay".into()),
    };
    let mut recorded = row("c", 2, &["runnable_delay"], true, true);
    recorded.basis = vec!["anchor:wakeup>5ms".into(), "evidence:runnable-share".into()];
    recorded.gate = "plans=3 offers=1 loss=0".into();
    recorded.target = "pid=42 start=9000".into();
    recorded.actions = "applied affinity, restored".into();
    recorded.external_work = "owned compile, pgid 77".into();
    let graded = grade(&truth, &recorded, "set-7");
    assert_eq!(graded.holdout_id, "set-7");
    assert_eq!(graded.hypothesis_basis, recorded.basis);
    assert_eq!(graded.gate_account, "plans=3 offers=1 loss=0");
    assert_eq!(graded.target_identity, "pid=42 start=9000");
    assert_eq!(graded.action_account, "applied affinity, restored");
    assert_eq!(graded.external_work_guardrail, "owned compile, pgid 77");
    // Nothing recorded stays empty: it is not filled with an invented witness.
    let bare = grade(
        &truth,
        &row("c", 2, &["runnable_delay"], false, true),
        "set-7",
    );
    assert!(bare.hypothesis_basis.is_empty() && bare.gate_account.is_empty());
    assert!(bare.target_identity.is_empty() && bare.action_account.is_empty());
    assert!(bare.external_work_guardrail.is_empty());
}

/// An action is allowed by what was observed, the contention case needs its own separated control, and each case of the
/// table is scored on its own (PLAN 4).
#[test]
fn actions_follow_the_evidence_and_every_case_is_scored_on_its_own() {
    // The injected runnable delay was not observed, yet an action was proposed: forbidden.
    let mut unseen = file();
    unseen.diagnoses[0] = row("cpu", 200, &[], false, true);
    let evaluation = evaluate(&unseen).unwrap();
    assert!(evaluation.cases[0].forbidden_action_proposed);
    assert_eq!(evaluation.cases[0].allowed_actions, "none");
    assert!(!evaluation.gate_passed);
    // Observed without its condition as well: the observation allows nothing.
    let mut always = file();
    always.diagnoses[0].untreated_reported = vec!["runnable_delay".into()];
    assert!(evaluate(&always).unwrap().cases[0].forbidden_action_proposed);

    let named = |ids: &[(&str, Option<&str>)]| {
        let truths: Vec<TruthRow> = ids.iter().map(|(id, cause)| truth(id, *cause)).collect();
        let diagnoses = ids
            .iter()
            .map(|(id, cause)| {
                let reported: Vec<&str> = cause.iter().copied().collect();
                let mut row = row(id, 200, &reported, cause.is_none(), false);
                if *id == "D1" || *id == "D3" {
                    row.external_work =
                        "workers=1 all_joined=true cleaned=true parent_cgroup=/x".into();
                }
                row
            })
            .collect();
        evaluate(&CaseFile {
            schema: 1,
            committed_unix: 100,
            truths_sha256: truths_digest(&truths),
            truths,
            diagnoses,
        })
        .unwrap()
    };
    let mut ids = vec![
        ("D0", None),
        ("D1", Some("runnable_delay")),
        ("P6-IO-b", Some("io_pressure")),
        ("D5", Some("gpu_bound")),
    ];
    assert!(!named(&ids).gate_passed, "D0 does not stand in for D2");
    ids.push(("D2", None));
    assert!(!named(&ids).gate_passed, "one CPU case is not two");
    ids.push(("D3", Some("runnable_delay")));
    let evaluation = named(&ids);
    assert!(evaluation.gate_passed);
    assert_eq!(evaluation.dimensions.len(), 22);
    let outcome = |id: &str| {
        evaluation
            .dimensions
            .iter()
            .find(|dimension| dimension.case_id == id)
            .unwrap()
            .outcome
    };
    for id in ["D0", "D1", "D2", "D5"] {
        assert_eq!(outcome(id), DimensionOutcome::Passed, "{id}");
    }
    for id in ["D4", "D21"] {
        assert_eq!(outcome(id), DimensionOutcome::NotRun, "{id}");
    }
}
