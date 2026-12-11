use serde_json::json;

use super::*;
use crate::autotune::research::{
    ResearchAction,
    child_ledger::Disposition,
    child_study::{Profile, StudyResult},
};

fn planned(result: Option<StudyResult>) -> Vec<Disposition> {
    vec![
        Disposition {
            study_sha256: "ab".repeat(32),
            profile: Profile::Long,
            stage: Stage::Action(ResearchAction::CpuAffinityProfile),
            result,
            reason: String::new(),
        },
        Disposition {
            study_sha256: "cd".repeat(32),
            profile: Profile::Cpu,
            stage: Stage::Screen,
            result: Some(StudyResult::Qualified),
            reason: String::new(),
        },
    ]
}

fn child(reconstruction: bool, receipts: bool) -> ChildVerification {
    ChildVerification {
        study: "abababababababab".into(),
        reconstruction,
        raw_files_verified: true,
        runtime_matched: true,
        problem: None,
        report: None,
        settlement: if receipts {
            crate::autotune::research::action_coverage::Settlement::Settled
        } else {
            crate::autotune::research::action_coverage::Settlement::NoMutation
        },
        action_receipts: receipts.then(|| json!([{}])),
        action_latency_result: None,
        described: None,
        prefix_cohort: None,
        replication: None,
        telemetry_receipts: None,
        completed_attempts: Vec::new(),
        completed_processes: Vec::new(),
        effective_graphics: None,
        resident: None,
    }
}

fn restored(children: Vec<ChildVerification>, planned: &[Disposition]) -> bool {
    ChildrenVerification {
        budget_problem: None,
        unsupported_exclusions: Vec::new(),
        children,
        missing: Vec::new(),
    }
    .actions_restored(planned)
}

#[test]
fn restoration_follows_what_became_of_each_action_not_whether_its_study_qualified() {
    use crate::autotune::research::action_coverage::Settlement;
    let qualified = planned(Some(StudyResult::Qualified));
    assert!(restored(vec![child(true, true)], &qualified));
    // Nothing is restored vacuously: no action study in the plan proves nothing.
    assert!(!restored(vec![child(true, true)], &[]));
    // An applied and restored action is restored even when its study did not qualify; an undecided one is not.
    let unqualified = planned(Some(StudyResult::Unqualified));
    assert!(restored(vec![child(true, true)], &unqualified));
    assert!(!restored(vec![child(true, true)], &planned(None)));
    // A child that failed verification, a qualified study that applied nothing, or no child at all.
    assert!(!restored(vec![child(false, true)], &qualified));
    assert!(!restored(vec![child(true, false)], &qualified));
    assert!(!restored(Vec::new(), &qualified));
    // A study that ran and recorded nothing about its action is unknown, whatever its result.
    let mut unknown = child(true, false);
    unknown.settlement = Settlement::Unknown;
    assert!(!restored(vec![unknown], &unqualified));
    // A study deferred or blocked before it ran holds nothing.
    for result in [StudyResult::DeferredBudget, StudyResult::Blocked] {
        assert!(restored(Vec::new(), &planned(Some(result))));
    }
}

#[test]
fn an_unrestored_settings_edit_leaves_a_trace_that_blocks_restoration() {
    use crate::autotune::research::profile_applier::pending_edit;
    let dir = tempfile::tempdir().unwrap();
    let settings = dir.path().join("UserSettings.json");
    assert!(!pending_edit(&settings));
    std::fs::write(dir.path().join("UserSettings.json.stutter-applied"), b"x").unwrap();
    assert!(
        pending_edit(&settings),
        "the applied marker alone is a trace"
    );
    std::fs::remove_file(dir.path().join("UserSettings.json.stutter-applied")).unwrap();
    std::fs::write(dir.path().join("UserSettings.json.stutter-original"), b"{}").unwrap();
    assert!(pending_edit(&settings), "the snapshot alone is a trace");
}
