use super::*;

/// A campaign that asks for the diagnosis cases runs each as a two-attempt study after its comparisons and ends. Here
/// nothing observes the attempts, so no case can show its condition: each is unqualified for that reason, and the
/// comparisons are unaffected.
#[test]
fn a_campaign_with_diagnosis_cases_runs_them_all_and_an_unobserved_case_qualifies_nothing() {
    use crate::autotune::research::child_study::Stage;
    let (_root, _results, mut driver, parent, campaign) =
        composed(Vec::new(), true, Some("c".repeat(64)), &|intent| {
            intent.diagnosis_cases = true
        });
    let mut done = false;
    for _ in 0..4000 {
        match driver.tick(&mut || Ok(())).unwrap() {
            Step::Done => {
                done = true;
                break;
            }
            stopped @ (Step::Stopped(_) | Step::Halted(_) | Step::OwnershipUnresolved(_)) => {
                panic!("{stopped:?} after {:?}", driver.dispositions())
            }
            _ => {}
        }
    }
    assert!(done, "{:?}", driver.dispositions());
    let all = driver.dispositions();
    let (cases, others): (Vec<_>, Vec<_>) = all
        .iter()
        .partition(|d| matches!(d.stage, Stage::Diagnosis(_)));
    assert_eq!((cases.len(), others.len()), (5, 8), "{all:?}");
    assert!(
        others
            .iter()
            .all(|d| d.result == Some(StudyResult::Qualified))
    );
    assert!(
        cases
            .iter()
            .all(|d| d.result == Some(StudyResult::Unqualified)
                && d.reason == "DiagnosisConditionUnproven"),
        "{cases:?}"
    );
    assert!(parent.diagnosis_cases);
    // The truths were frozen; without a row for any case there is no scored capture.
    use std::os::fd::AsRawFd;
    let root = std::path::PathBuf::from(format!("/proc/self/fd/{}", campaign.as_raw_fd()));
    assert!(root.join("oracle-truth-campaign.json").is_file());
    // The campaign gate is rebuilt from the case studies: with nothing observed no case can be scored.
    use crate::autotune::research::oracle_cases::diagnosis_campaign::evaluate_reconstructed;
    let refused = evaluate_reconstructed(&campaign, &parent).unwrap_err();
    assert!(
        matches!(
            refused,
            "OracleCaseNotReconstructed" | "OracleCaseConditionNotShown"
        ),
        "{refused}"
    );
    // A commitment that no longer says the planned truths is refused before any case is read.
    let truths = root.join("oracle-truth-campaign.json");
    let changed = std::fs::read_to_string(&truths)
        .unwrap()
        .replace("runnable_delay", "gpu_bound");
    std::fs::write(&truths, changed).unwrap();
    assert_eq!(
        evaluate_reconstructed(&campaign, &parent).unwrap_err(),
        "OracleTruthsNotTheCommittedOnes"
    );
}
