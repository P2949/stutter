//! Legitimate exclusions stand for a qualified study only where PLAN allows: a feature no authorized
//! build supports. Nothing else that was blocked is ever read as acceptable.

use super::*;

fn blocked(stage: Stage, reason: &str) -> Disposition {
    Disposition {
        reason: reason.into(),
        ..study(stage, Some(StudyResult::Blocked))
    }
}

#[test]
fn a_feature_no_build_supports_is_a_finding_and_resolves_g7() {
    let feature = Stage::Feature(ResearchFactor::NtSync);
    let excluded = blocked(feature, "BlockedNoEligibleSource");
    assert!(legitimately_excluded(&excluded) && resolved(&excluded));
    let verdicts = run(std::slice::from_ref(&excluded), true, false);
    assert!(of(&verdicts, "G7").blockers.is_empty());

    // Mixed with a qualified feature it still resolves; with an unqualified one it does not.
    let qualified = study(
        Stage::Feature(ResearchFactor::Fsr4),
        Some(StudyResult::Qualified),
    );
    assert!(
        of(&run(&[excluded.clone(), qualified], true, false), "G7")
            .blockers
            .is_empty()
    );
    let unqualified = study(
        Stage::Feature(ResearchFactor::Fsr4),
        Some(StudyResult::Unqualified),
    );
    assert_eq!(
        of(&run(&[excluded, unqualified], true, false), "G7").blockers,
        ["FeatureNotQualified"]
    );
}

#[test]
fn nothing_else_blocked_is_acceptable() {
    // A different reason, a different stage, or a failure is never an exclusion.
    for stage in [
        Stage::Screen,
        Stage::Pilot,
        Stage::Confirm,
        Stage::Holdout,
        Stage::Action(ResearchAction::CpuAffinityProfile),
    ] {
        assert!(
            !resolved(&blocked(stage, "BlockedNoEligibleSource")),
            "{stage:?}"
        );
    }
    let feature = Stage::Feature(ResearchFactor::NtSync);
    assert!(!resolved(&blocked(feature, "BlockedGpuStability")));
    assert!(!resolved(&Disposition {
        reason: "BlockedNoEligibleSource".into(),
        ..study(feature, Some(StudyResult::Failed))
    }));
    assert!(!resolved(&study(feature, None)));
}

#[test]
fn an_eligible_feature_whose_function_was_never_established_is_never_an_exclusion() {
    let feature = Stage::Feature(ResearchFactor::Fsr4);
    let unobservable = Disposition {
        reason: "FeatureNotObservable".into(),
        ..study(feature, Some(StudyResult::Unqualified))
    };
    // The control existed and reached the game: eligible but unproven is not tested, so G7 cannot rest on it.
    assert!(!legitimately_excluded(&unobservable) && !resolved(&unobservable));
    // Reported off, unproven activation or missing function proof are never exclusions.
    for reason in [
        "FeatureActivatedButNotFunctional",
        "FeatureFunctionalUnproven",
        "FeatureActivationUnproven",
    ] {
        let study = Disposition {
            reason: reason.into(),
            ..study(feature, Some(StudyResult::Unqualified))
        };
        assert!(!resolved(&study), "{reason}");
    }
    // Never for an action or comparison study.
    let action = Disposition {
        reason: "FeatureNotObservable".into(),
        ..study(
            Stage::Action(ResearchAction::CpuAffinityProfile),
            Some(StudyResult::Unqualified),
        )
    };
    assert!(!resolved(&action));
}

#[test]
fn a_justified_no_op_resolves_g5_only_beside_a_passing_owned_pressure_control() {
    let action = Stage::Action(ResearchAction::CpuAffinityProfile);
    let noop = Disposition {
        reason: "ActionNotIndicated".into(),
        ..study(action, Some(StudyResult::Unqualified))
    };
    assert!(not_indicated(&noop) && resolved(&noop));
    let mut studies = full(Some(StudyResult::Qualified));
    studies.retain(|s| !matches!(s.stage, Stage::Action(_)));
    studies.push(noop.clone());
    let g5 = |control: Result<(), &'static str>| {
        let verdicts = gates(&GateInputs {
            raw_files_verified: true,
            loaded_runtime_qualified: true,
            child_studies: &studies,
            child_reports_verified: true,
            restoration_verified: true,
            health_blocked: false,
            telemetry: None,
            replication: Some(true),
            fault_matrix: Err("NoFaultMatrixReceipt"),
            pressure_control: control,
            resident_observation: Ok(()),
            protected_state: Ok(()),
            hardware: Ok(()),
            control_socket: None,
            deployment: Default::default(),
            lease: None,
            host: None,
        });
        of(&verdicts, "G5").clone()
    };
    let with = g5(Ok(()));
    assert!(with.blockers.is_empty() && with.notes == ["ActionAbstainedNoPressure"]);
    // Without the control the abstention proves nothing about the controller's ability to act.
    assert_eq!(g5(Err("NoPressureControl")).blockers, ["NoPressureControl"]);
    // A refusal for another reason is never a justified no-op.
    let refused = Disposition {
        reason: "ActionEvidenceMissing".into(),
        ..noop
    };
    assert!(!not_indicated(&refused));
}

#[test]
fn g3_needs_the_mandatory_resident_observation_whether_or_not_any_direct_frame_receipt_exists() {
    let studies = full(Some(StudyResult::Qualified));
    let g3 = |telemetry: Option<(u32, u32)>, resident: Result<(), &'static str>| {
        let verdicts = gates(&GateInputs {
            raw_files_verified: true,
            loaded_runtime_qualified: true,
            child_studies: &studies,
            child_reports_verified: true,
            restoration_verified: true,
            health_blocked: false,
            telemetry,
            replication: Some(true),
            fault_matrix: Err("NoFaultMatrixReceipt"),
            pressure_control: Err("NoPressureControl"),
            resident_observation: resident,
            protected_state: Ok(()),
            hardware: Ok(()),
            control_socket: None,
            deployment: Default::default(),
            lease: None,
            host: None,
        });
        of(&verdicts, "G3").clone()
    };
    // Native-only: no direct frames, but the resident runtime did observe the game: accepted, with the note.
    let native_only = g3(None, Ok(()));
    assert!(native_only.accepted && native_only.notes == ["DirectFrameEvidenceNotCollected"]);
    // No direct frames and no resident observation: nothing stands under G3.
    assert_eq!(
        g3(None, Err("ResidentObservationNotCollected")).blockers,
        ["ResidentObservationNotCollected"]
    );
    // Healthy direct frames never stand in for the mandatory observation.
    assert_eq!(
        g3(Some((4, 4)), Err("ResidentObservationTooSparse")).blockers,
        ["ResidentObservationTooSparse"]
    );
    // A bad frame source is only a rejected frame-primary claim; the missing observation is what blocks.
    let both = g3(Some((1, 4)), Err("ResidentObservationNotCollected"));
    assert_eq!(both.blockers, ["ResidentObservationNotCollected"]);
    assert_eq!(both.notes, ["FramePrimaryClaimRejected"]);
}

#[test]
fn preparation_requires_a_live_nonterminal_lease_and_terminal_verification_requires_release() {
    let mut lease = LeaseFacts {
        chain_valid: true,
        transitions_valid: true,
        header_matches_intent: true,
        terminal: false,
        for_this_campaign: true,
        owner_live: Some(true),
        admission: ADMITTED,
    };
    assert!(lease_blockers(Some(lease), true).is_empty());
    assert!(lease_blockers(Some(lease), false).contains(&"LeaseNotSettled"));
    lease.owner_live = Some(false);
    assert!(lease_blockers(Some(lease), true).contains(&"LeaseOwnerNotHeld"));
    lease.terminal = true;
    assert!(lease_blockers(Some(lease), false).is_empty());
    assert!(lease_blockers(Some(lease), true).contains(&"LeaseAlreadyTerminal"));
}
