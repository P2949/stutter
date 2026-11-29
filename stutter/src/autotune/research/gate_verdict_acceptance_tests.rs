//! The acceptance model: which studies a gate needs and which are spare beside them.

use super::*;

fn decided(stage: Stage, id: char, result: StudyResult, reason: &str) -> Disposition {
    Disposition {
        study_sha256: id.to_string().repeat(64),
        reason: reason.into(),
        ..study(stage, Some(result))
    }
}

/// The scheduler reserves one action study, so one path is all acceptance may require: the others are spare when the
/// budget or the inventory left them out, and still block when they ran and failed.
#[test]
fn one_action_path_satisfies_the_gate_and_only_a_benign_other_action_is_spare() {
    use ResearchAction::{CgroupPlacement, CpuAffinityProfile};
    let mut base = full(Some(StudyResult::Qualified));
    base.retain(|s| !matches!(s.stage, Stage::Action(_)));
    let with = |second: Disposition| {
        let mut studies = base.clone();
        studies.push(decided(
            Stage::Action(CpuAffinityProfile),
            'b',
            StudyResult::Qualified,
            "",
        ));
        studies.push(second);
        studies
    };
    let other = |result, reason| decided(Stage::Action(CgroupPlacement), 'c', result, reason);
    for benign in [
        other(StudyResult::DeferredBudget, "TimeBudget"),
        other(StudyResult::Blocked, "BlockedNoEligibleSource"),
        other(StudyResult::Unqualified, "ActionNotIndicated"),
    ] {
        let studies = with(benign);
        assert_eq!(
            of(&run(&studies, true, false), "G5").blockers,
            [""; 0],
            "{studies:?}"
        );
    }
    for harmful in [
        other(StudyResult::Failed, "IncompleteAttempts"),
        other(StudyResult::Unqualified, "RawEvidenceUnverified"),
        other(StudyResult::Blocked, "BlockedPredecessorCorrupt"),
    ] {
        let studies = with(harmful);
        assert_eq!(
            of(&run(&studies, true, false), "G5").blockers,
            ["ActionNotQualified"],
            "{studies:?}"
        );
    }
    // Deferring every action leaves no path at all.
    let mut none = base.clone();
    none.push(other(StudyResult::DeferredBudget, "TimeBudget"));
    assert_eq!(
        of(&run(&none, true, false), "G5").blockers,
        ["ActionNotQualified"]
    );
}

#[test]
fn a_deferred_feature_is_said_and_is_spare_only_beside_a_qualified_one() {
    let deferred = decided(
        Stage::Feature(ResearchFactor::Fsr4),
        'd',
        StudyResult::DeferredBudget,
        "TimeBudget",
    );
    let mut studies = full(Some(StudyResult::Qualified));
    studies.push(deferred.clone());
    let verdicts = run(&studies, true, false);
    let g7 = of(&verdicts, "G7");
    assert!(g7.accepted && g7.notes == ["FeatureDeferredBudget"]);
    studies.retain(|s| !matches!(s.stage, Stage::Feature(_)));
    studies.push(deferred);
    assert_eq!(
        of(&run(&studies, true, false), "G7").blockers,
        ["FeatureNotQualified"]
    );
}
