use super::*;

/// DX-11: cutting a study short keeps what its settled attempt said about why.
#[test]
fn a_study_cut_short_keeps_the_recovered_terminal_class_and_health_halt() {
    let study = cpu_screen();
    let class = crate::autotune::research::driver::FailureClass::Integrity;
    let mut integrity = good(&study);
    integrity.terminal_failure = Some(class);
    let mut health = good(&study);
    health.health_halt = true;
    for (recovered, code) in [(integrity, class.terminal_code()), (health, "GpuReset")] {
        let (mut failed, _) = executor(Ok(true), Ok(()), Err("steam went away"));
        failed.attempts.recovered = Some(recovered.clone());
        let outcome = run_to_end(&mut failed, &study).unwrap();
        assert_eq!((outcome.reason, outcome.halt), (code, true));
        let (mut stopped, _) = executor(Ok(true), Ok(()), Ok(good(&study)));
        stopped.attempts.slow_polls = 5;
        stopped.attempts.recovered = Some(recovered);
        assert_eq!(stopped.poll(&study, 100).unwrap(), None);
        let outcome = stopped.abort_study(&study).unwrap().unwrap();
        assert_eq!((outcome.reason, outcome.halt), (code, true));
    }
}

#[test]
fn a_feature_or_action_study_is_not_qualified_by_benchmark_attempts_alone() {
    use crate::autotune::research::{ResearchAction, ResearchFactor};
    let mut intent = base_intent();
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    intent.actions = vec![ResearchAction::CpuAffinityProfile];
    intent.factors = vec![ResearchFactor::NtSync];
    let plan = plan(&intent).unwrap();
    let feature = plan
        .iter()
        .find(|s| matches!(s.stage, Stage::Feature(_)))
        .unwrap();
    let action = plan
        .iter()
        .find(|s| matches!(s.stage, Stage::Action(_)))
        .unwrap();
    let confirm = plan
        .iter()
        .find(|s| matches!(s.stage, Stage::Confirm))
        .unwrap();
    let run_with = |study: &ChildStudy, evidence: Option<bool>| {
        let mut outcome = good(study);
        outcome.stage_evidence = evidence;
        let (mut exec, _) = executor(Ok(true), Ok(()), Ok(outcome));
        run_to_end(&mut exec, study).unwrap()
    };
    // Clean benchmark counts, context and evidence, but no proof the factor was active.
    let unproven = run_with(feature, None);
    assert_eq!(
        (unproven.result, unproven.reason),
        (StudyResult::Unqualified, "FeatureActivationUnproven")
    );
    let no_action = run_with(action, None);
    assert_eq!(
        (no_action.result, no_action.reason),
        (StudyResult::Unqualified, "ActionEvidenceMissing")
    );
    let denied = run_with(feature, Some(false));
    assert_eq!(denied.result, StudyResult::Unqualified);
    // With the stage's own evidence they qualify; a plain comparison never needed it.
    assert_eq!(run_with(feature, Some(true)).result, StudyResult::Qualified);
    let unmeasured = run_with(action, Some(true)); // applied and restored, but never measured
    assert_eq!(unmeasured.reason, "ActionMetricUnavailable");
    assert_eq!(run_with(confirm, None).result, StudyResult::Qualified);
}
