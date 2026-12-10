use super::*;

#[test]
fn recovery_checks_attempt_journal_even_when_lease_never_recorded_launching() {
    for evidence in 0..5 {
        let campaign = tempfile::tempdir().unwrap();
        let study = tempfile::tempdir().unwrap();
        for dir in [&campaign, &study] {
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let metadata = std::fs::metadata(study.path()).unwrap();
        let root = crate::autotune::research::StudyRootIdentity {
            device: std::os::unix::fs::MetadataExt::dev(&metadata),
            inode: std::os::unix::fs::MetadataExt::ino(&metadata),
        };
        let (mut intent, mut facts) = fixture();
        intent.tools.push(crate::autotune::research::ResearchTool {
            source: crate::autotune::research::ProtonSource::ValveStable,
            identity_sha256: "2".repeat(64),
        });
        facts.tools = intent.tools.clone();
        intent.study_root = Some(root);
        facts.study_root = Some(root);
        let digest = intent.digest().unwrap();
        let mut first = ResearchCoordinator::new(
            Some(campaign.path().to_path_buf()),
            Some(facts.clone()),
            "Ready",
        );
        first.set_study_dir(Some(study.path().to_path_buf()));
        assert!(
            send(
                &mut first,
                ResearchRequest::Submit {
                    intent: Box::new(intent.clone())
                },
                100
            )
            .contains("await_safe_window")
        );
        let child = study.path().join(&digest[..16]);
        std::fs::create_dir(&child).unwrap();
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o700)).unwrap();
        let journal = child.join("journal");
        std::fs::create_dir(&journal).unwrap();
        std::fs::set_permissions(&journal, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dispatch = child.join("dispatch");
        std::fs::create_dir(&dispatch).unwrap();
        std::fs::set_permissions(&dispatch, std::fs::Permissions::from_mode(0o700)).unwrap();
        let evidence_dir = child.join("evidence");
        std::fs::create_dir(&evidence_dir).unwrap();
        std::fs::set_permissions(&evidence_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let intent_path = child.join("intent.json");
        std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
        std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        if evidence == 1 {
            std::fs::write(journal.join("0000.started"), b"interrupted").unwrap();
        } else if evidence == 2 {
            std::fs::create_dir(dispatch.join("0000")).unwrap();
        } else if evidence == 3 {
            std::fs::remove_dir(&dispatch).unwrap();
        }
        drop(first);
        let mut restarted =
            ResearchCoordinator::new(Some(campaign.path().to_path_buf()), Some(facts), "Ready");
        restarted.set_study_dir(Some(study.path().to_path_buf()));
        let result = restarted.prepare_recovery(101).unwrap().run();
        assert_eq!(
            result.is_err(),
            (1..=3).contains(&evidence),
            "evidence={evidence} error={:?}",
            result.as_ref().err().map(|error| format!("{error:#}"))
        );
        let replacement = tempfile::tempdir().unwrap();
        if evidence == 4 {
            restarted.set_study_dir(Some(replacement.path().to_path_buf()));
        }
        restarted.finish_recovery(result);
        assert!(restarted.owns_action_slot());
        if evidence != 0 {
            assert!(
                send(&mut restarted, ResearchRequest::Cancel {}, 102).contains("UnsafeToResume")
            );
        }
        if evidence == 4 {
            restarted.set_study_dir(Some(study.path().to_path_buf()));
            let retry = restarted.prepare_recovery(103).unwrap();
            restarted.finish_recovery(retry.run());
            assert!(
                send(&mut restarted, ResearchRequest::Status {}, 103).contains("await_safe_window")
            );
        }
    }
}

#[test]
fn settled_prelaunch_campaign_releases_slot_even_when_live_steam_facts_are_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first = ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts), "Ready");
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    send(&mut first, ResearchRequest::Cancel {}, 101);
    drop(first);

    let mut restarted =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), None, "BlockedSteamLogin");
    assert!(restarted.owns_action_slot());
    restarted.set_mutable_action_present(true);
    assert!(restarted.prepare_recovery(102).is_none());
    restarted.set_mutable_action_present(false);
    let job = restarted.prepare_recovery(102).unwrap();
    let result = job.run();
    restarted.set_mutable_action_present(true);
    restarted.finish_recovery(result);
    assert!(restarted.owns_action_slot());
    restarted.set_mutable_action_present(false);
    let retry = restarted.prepare_recovery(102).unwrap();
    restarted.finish_recovery(retry.run());
    assert!(!restarted.owns_action_slot());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 102).contains("aborted"));
}

#[test]
fn recovered_restoring_phase_is_verified_and_sealed_blocked() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts.clone()), "Ready");
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    first
        .active
        .as_mut()
        .unwrap()
        .lease
        .advance(ResearchPhase::Restoring, 101)
        .unwrap();
    drop(first);

    let mut restarted =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts), "Ready");
    let recovered = restarted.prepare_recovery(102).unwrap().run().unwrap();
    assert_eq!(recovered.terminal_code, Some("RecoveredRestoring"));
    assert_eq!(
        recovered.lease.as_ref().unwrap().phase(),
        ResearchPhase::Blocked
    );
    restarted.finish_recovery(Ok(recovered));
    assert!(restarted.status().contains("RecoveredRestoring"));
}

#[test]
fn recovery_preserves_the_current_campaign_header_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts.clone()), "Ready");
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    drop(first);

    let mut changed = facts;
    changed.source_sha256 = "9".repeat(64);
    let mut restarted =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(changed), "Ready");
    let error = match restarted.prepare_recovery(101).unwrap().run() {
        Ok(_) => panic!("a campaign with changed facts must not recover"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("campaign header mismatch"));
}

#[test]
fn launching_lease_with_empty_dispatch_and_journal_recovers_as_pre_dispatch() {
    let campaign_root = tempfile::tempdir().unwrap();
    let study_root = tempfile::tempdir().unwrap();
    for dir in [&campaign_root, &study_root] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let metadata = std::fs::metadata(study_root.path()).unwrap();
    let root = crate::autotune::research::StudyRootIdentity {
        device: std::os::unix::fs::MetadataExt::dev(&metadata),
        inode: std::os::unix::fs::MetadataExt::ino(&metadata),
    };
    let (mut intent, facts) = fixture();
    intent.study_root = Some(root);
    let digest = intent.digest().unwrap();
    let mut coordinator = ResearchCoordinator::new(
        Some(campaign_root.path().to_path_buf()),
        Some({
            let mut facts = facts;
            facts.study_root = Some(root);
            facts
        }),
        "Ready",
    );
    coordinator.set_study_dir(Some(study_root.path().to_path_buf()));
    assert!(
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent.clone()),
            },
            100,
        )
        .contains("await_safe_window")
    );
    drop(coordinator);

    let campaign = study_root.path().join(&digest[..16]);
    std::fs::create_dir(&campaign).unwrap();
    std::fs::set_permissions(&campaign, std::fs::Permissions::from_mode(0o700)).unwrap();
    let intent_path = campaign.join("intent.json");
    std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
    std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    for part in ["journal", "dispatch", "evidence"] {
        let path = campaign.join(part);
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut lease = CampaignLease::recover(
        crate::syscall::open_dir_no_symlinks(campaign_root.path()).unwrap(),
        &{
            let mut facts = fixture().1;
            facts.study_root = Some(root);
            facts
        },
        101,
    )
    .unwrap();
    lease.advance(ResearchPhase::Launching, 101).unwrap();
    drop(lease);

    let mut restarted = ResearchCoordinator::new(
        Some(campaign_root.path().to_path_buf()),
        Some({
            let mut facts = fixture().1;
            facts.study_root = Some(root);
            facts
        }),
        "Ready",
    );
    restarted.set_study_dir(Some(study_root.path().to_path_buf()));
    let job = restarted.prepare_recovery(102).unwrap();
    let result = job.run().unwrap();
    assert_eq!(result.terminal_code, Some("InterruptedBeforeDispatch"));
    assert_eq!(
        result.lease.as_ref().unwrap().phase(),
        ResearchPhase::Blocked
    );
}

#[test]
fn started_attempt_without_dispatch_recovers_as_pre_dispatch_before_the_lease_launch_event() {
    use crate::autotune::research::{
        AttemptOutcome, ResearchJournal,
        dispatch_context::DispatchContextV1,
        driver::{ClaimSettlementGuard, ClaimSettlementVerifier, build_schedule},
        recovery_gather::RecoveryWitnesses,
    };

    struct NoClaims;
    impl ClaimSettlementVerifier for NoClaims {
        fn verify_process(
            &mut self,
            _: &std::fs::File,
            _: &DispatchContextV1,
            _: &crate::autotune::research::launch_ticket::ResearchLaunchTicketV1,
        ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
            anyhow::bail!("no dispatch context exists")
        }
        fn verify_worker(
            &mut self,
            _: &DispatchContextV1,
        ) -> anyhow::Result<Box<dyn ClaimSettlementGuard>> {
            anyhow::bail!("no dispatch context exists")
        }
    }

    let campaign_root = tempfile::tempdir().unwrap();
    let study_root = tempfile::tempdir().unwrap();
    for dir in [&campaign_root, &study_root] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let metadata = std::fs::metadata(study_root.path()).unwrap();
    let root = crate::autotune::research::StudyRootIdentity {
        device: std::os::unix::fs::MetadataExt::dev(&metadata),
        inode: std::os::unix::fs::MetadataExt::ino(&metadata),
    };
    let (mut intent, mut facts) = fixture();
    intent.study_root = Some(root);
    facts.study_root = Some(root);
    intent.tools.push(crate::autotune::research::ResearchTool {
        source: crate::autotune::research::ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    facts.tools = intent.tools.clone();
    let digest = intent.digest().unwrap();
    let mut coordinator = ResearchCoordinator::new(
        Some(campaign_root.path().to_path_buf()),
        Some(facts.clone()),
        "Ready",
    );
    coordinator.set_study_dir(Some(study_root.path().to_path_buf()));
    assert!(
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent.clone()),
            },
            100,
        )
        .contains("await_safe_window")
    );
    drop(coordinator);

    let campaign = study_root.path().join(&digest[..16]);
    std::fs::create_dir(&campaign).unwrap();
    std::fs::set_permissions(&campaign, std::fs::Permissions::from_mode(0o700)).unwrap();
    let intent_path = campaign.join("intent.json");
    std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
    std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    for part in ["journal", "dispatch", "evidence"] {
        let path = campaign.join(part);
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut journal = ResearchJournal::open(
        crate::syscall::open_dir_no_symlinks(&campaign.join("journal")).unwrap(),
        intent.uid,
        build_schedule(&intent).unwrap(),
    )
    .unwrap();
    let expected_slot = journal.start().unwrap();
    drop(journal);

    let recovery_factory: crate::autotune::runtime::research_recovery::RecoveryFactory =
        std::sync::Arc::new(|_| {
            Ok(RecoveryWitnesses {
                unit_state: Box::new(|_| {
                    Ok(crate::autotune::research::launch_txn::UnitState::Absent)
                }),
                unit_invocation: Box::new(|_| Ok(None)),
                process_tree_settled: Box::new(|_, _| Ok(true)),
                outstanding_worker_tokens: Box::new(|| Ok(0)),
                transactions_restored: Box::new(|| Ok(true)),
                claim_verifier: Box::new(NoClaims),
                worker_history: None,
            })
        });
    let lease = CampaignLease::recover(
        crate::syscall::open_dir_no_symlinks(campaign_root.path()).unwrap(),
        &facts,
        101,
    )
    .unwrap();
    drop(lease);
    let mut restarted = ResearchCoordinator::new(
        Some(campaign_root.path().to_path_buf()),
        Some(facts),
        "Ready",
    );
    restarted.set_study_dir(Some(study_root.path().to_path_buf()));
    restarted.set_recovery_factory(Some(recovery_factory));
    let result = restarted.prepare_recovery(102).unwrap().run().unwrap();
    assert_eq!(
        result.lease.as_ref().unwrap().phase(),
        ResearchPhase::Blocked
    );
    assert_eq!(result.terminal_code, None);
    let journal = ResearchJournal::open(
        crate::syscall::open_dir_no_symlinks(&campaign.join("journal")).unwrap(),
        intent.uid,
        build_schedule(&intent).unwrap(),
    )
    .unwrap();
    let record = journal.verify().unwrap().remove(0);
    assert_eq!(record.slot, expected_slot);
    assert!(matches!(
        record.outcome,
        AttemptOutcome::Failed { ref code } if code == "InterruptedBeforeDispatch"
    ));
}

#[test]
fn absent_live_facts_never_resume_a_nonterminal_campaign() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts.clone()), "Ready");
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    drop(first);

    let mut restarted =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), None, "BlockedSteamLogin");
    let job = restarted.prepare_recovery(101).unwrap();
    restarted.finish_recovery(job.run());
    assert!(restarted.owns_action_slot());
    assert!(restarted.prepare_recovery(102).is_none());
    restarted.set_host_context(Ok(facts));
    let job = restarted.prepare_recovery(103).unwrap();
    restarted.finish_recovery(job.run());
    assert!(restarted.owns_action_slot());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 103).contains("await_safe_window"));
}

#[test]
fn restart_recovers_only_verified_prelaunch_boundaries_and_reserves_the_slot() {
    for paused in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let (intent, facts) = fixture();
        let mut first = ResearchCoordinator::new(
            Some(dir.path().to_path_buf()),
            Some(facts.clone()),
            "BlockedHostIdentity",
        );
        send(
            &mut first,
            ResearchRequest::Submit {
                intent: Box::new(intent),
            },
            100,
        );
        if paused {
            send(&mut first, ResearchRequest::Pause {}, 101);
        }
        drop(first);

        let mut restarted = ResearchCoordinator::new(
            Some(dir.path().to_path_buf()),
            Some(facts),
            "BlockedHostIdentity",
        );
        assert!(restarted.owns_action_slot());
        let job = restarted.prepare_recovery(102).unwrap();
        assert!(!restarted.host_refresh_complete());
        assert!(restarted.prepare_recovery(102).is_none());
        restarted.finish_recovery(job.run());
        assert!(restarted.host_refresh_complete());
        let status = send(&mut restarted, ResearchRequest::Status {}, 102);
        assert!(status.contains(if paused {
            "paused"
        } else {
            "await_safe_window"
        }));
        assert!(restarted.owns_action_slot());
        assert!(send(&mut restarted, ResearchRequest::Cancel {}, 103).contains("aborted"));
        assert!(!restarted.owns_action_slot());
    }
}

#[test]
fn restart_refuses_changed_identity_and_any_unverified_launch_history() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    drop(first);
    let mut changed = facts.clone();
    changed.source_sha256 = "9".repeat(64);
    let mut restarted = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(changed),
        "BlockedHostIdentity",
    );
    let job = restarted.prepare_recovery(101).unwrap();
    restarted.finish_recovery(job.run());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 101).contains("UnsafeToResume"));
    assert!(restarted.owns_action_slot());
    assert!(restarted.prepare_recovery(102).is_none());
    drop(restarted);

    let mut lease = CampaignLease::recover(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        &facts,
        102,
    )
    .unwrap();
    for phase in [
        ResearchPhase::Launching,
        ResearchPhase::Attesting,
        ResearchPhase::Warmup,
        ResearchPhase::Measuring,
        ResearchPhase::Sealing,
        ResearchPhase::Analysing,
        ResearchPhase::NextArm,
        ResearchPhase::AwaitSafeWindow,
    ] {
        lease.advance(phase, 102).unwrap();
    }
    lease.advance(ResearchPhase::Restoring, 102).unwrap();
    lease.advance(ResearchPhase::Aborted, 102).unwrap();
    drop(lease);
    let count = std::fs::read_dir(dir.path()).unwrap().count();
    let mut restarted = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    let job = restarted.prepare_recovery(103).unwrap();
    restarted.finish_recovery(job.run());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 103).contains("UnsafeToResume"));
    assert!(restarted.owns_action_slot());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), count);
    let mut without_facts =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), None, "BlockedSteamLogin");
    let job = without_facts.prepare_recovery(103).unwrap();
    without_facts.finish_recovery(job.run());
    assert!(without_facts.owns_action_slot());
}

#[test]
fn a_recovered_completed_lease_stays_terminal_until_artifacts_are_verified() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut changed_facts = facts.clone();
    changed_facts.boot_id = "later-boot".into();
    let mut lease = CampaignLease::create(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        intent,
        facts,
        100,
        std::process::id(),
        1,
    )
    .unwrap();
    for phase in [
        ResearchPhase::Preflight,
        ResearchPhase::Prepared,
        ResearchPhase::AwaitSafeWindow,
        ResearchPhase::Restoring,
        ResearchPhase::Completed,
    ] {
        lease.advance(phase, 101).unwrap();
    }
    drop(lease);
    let mut restarted =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), None, "BlockedSteamLogin");
    let job = restarted.prepare_recovery(102).unwrap();
    restarted.finish_recovery(job.run());
    let terminal = restarted.terminal.as_ref().unwrap();
    assert_eq!(terminal.phase, ResearchPhase::Completed);
    assert_eq!(terminal.code, "CompletedNeedsVerification");
    assert!(restarted.owns_action_slot());
    assert!(restarted.finalization_due());
    restarted.drive_finalization(103);
    assert_eq!(
        restarted.terminal.as_ref().unwrap().code,
        "TerminalVerificationFailed"
    );
    assert!(restarted.owns_action_slot());
    drop(restarted);
    let mut historical =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(changed_facts), "Ready");
    let job = historical.prepare_recovery(104).unwrap();
    historical.finish_recovery(job.run());
    assert_eq!(
        historical.terminal.as_ref().unwrap().phase,
        ResearchPhase::Completed
    );
    assert_eq!(
        historical.terminal.as_ref().unwrap().code,
        "CompletedNeedsVerification"
    );
}

#[test]
fn a_prepared_restoring_lease_is_scheduled_for_reverification_after_restart() {
    use crate::autotune::research::{
        ProtonSource, ResearchJournal, ResearchTool,
        driver::build_schedule,
        report_store::{build_from_dirs, write_new, write_report},
    };
    let lease_dir = tempfile::tempdir().unwrap();
    let study_root = tempfile::tempdir().unwrap();
    for dir in [&lease_dir, &study_root] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let meta = std::fs::metadata(study_root.path()).unwrap();
    let root = crate::autotune::research::StudyRootIdentity {
        device: std::os::unix::fs::MetadataExt::dev(&meta),
        inode: std::os::unix::fs::MetadataExt::ino(&meta),
    };
    let (mut intent, mut facts) = fixture();
    intent.study_root = Some(root);
    facts.study_root = Some(root);
    intent.tools.push(ResearchTool {
        source: ProtonSource::ValveStable,
        identity_sha256: "b".repeat(64),
    });
    facts.tools = intent.tools.clone();
    intent.max_attempts = 4;
    let digest = intent.digest().unwrap();
    let campaign = study_root.path().join(&digest[..16]);
    for path in [
        &campaign,
        &campaign.join("journal"),
        &campaign.join("dispatch"),
        &campaign.join("evidence"),
    ] {
        std::fs::create_dir(path).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let campaign_file = File::open(&campaign).unwrap();
    write_new(
        &campaign_file,
        "intent.json",
        &serde_json::to_vec(&intent).unwrap(),
    )
    .unwrap();
    let journal = ResearchJournal::open(
        crate::syscall::open_dir_no_symlinks(&campaign.join("journal")).unwrap(),
        intent.uid,
        build_schedule(&intent).unwrap(),
    )
    .unwrap();
    let report = build_from_dirs(
        &intent,
        &journal,
        &File::open(campaign.join("evidence")).unwrap(),
    )
    .unwrap();
    drop(journal);
    write_report(&campaign_file, &report).unwrap();
    let report_bytes = std::fs::read(campaign.join("report.json")).unwrap();
    write_new(&campaign_file, "finalization-prepared.json", &serde_json::to_vec(&serde_json::json!({
        "schema": 1, "intent_sha256": digest, "report_sha256": stutter_core::hash::sha256_hex(&report_bytes),
        "target_phase": "blocked", "verdict": {},
    })).unwrap()).unwrap();
    let mut lease = CampaignLease::create(
        crate::syscall::open_dir_no_symlinks(lease_dir.path()).unwrap(),
        intent,
        facts.clone(),
        100,
        std::process::id(),
        1,
    )
    .unwrap();
    for phase in [
        ResearchPhase::Preflight,
        ResearchPhase::Prepared,
        ResearchPhase::AwaitSafeWindow,
        ResearchPhase::Restoring,
    ] {
        lease.advance(phase, 101).unwrap();
    }
    drop(lease);
    let mut restarted =
        ResearchCoordinator::new(Some(lease_dir.path().to_path_buf()), Some(facts), "Ready");
    restarted.set_study_dir(Some(study_root.path().to_path_buf()));
    let job = restarted.prepare_recovery(102).unwrap();
    restarted.finish_recovery(job.run());
    assert_eq!(
        restarted.active.as_ref().unwrap().lease.phase(),
        ResearchPhase::Restoring
    );
    assert!(restarted.finalization_due());
    assert!(restarted.owns_action_slot());
}
#[path = "research_control_recovery_followup_tests.rs"]
mod followup;
