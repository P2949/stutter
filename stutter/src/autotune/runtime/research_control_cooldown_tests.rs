//! A campaign that crash recovery ends states what the controller held; one found already finished is left as it is.

use super::*;

#[test]
fn a_campaign_ended_by_recovery_seals_the_cooldown_and_a_finished_one_is_not_added_to() {
    let campaign = tempfile::tempdir().unwrap();
    let study = tempfile::tempdir().unwrap();
    for dir in [&campaign, &study] {
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let meta = std::fs::metadata(study.path()).unwrap();
    let root = crate::autotune::research::StudyRootIdentity {
        device: std::os::unix::fs::MetadataExt::dev(&meta),
        inode: std::os::unix::fs::MetadataExt::ino(&meta),
    };
    let (mut intent, mut facts) = fixture();
    intent.study_root = Some(root);
    facts.study_root = Some(root);
    let cooldown = crate::autotune::research::cooldown_record::CooldownSnapshot::of(
        Some(290_000_000_000),
        &Default::default(),
        200_000_000_000,
    );
    let coordinator = || {
        let mut coordinator = ResearchCoordinator::new(
            Some(campaign.path().to_path_buf()),
            Some(facts.clone()),
            "Ready",
        );
        coordinator.set_study_dir(Some(study.path().to_path_buf()));
        coordinator
    };
    let mut first = coordinator();
    send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent.clone()),
        },
        100,
    );
    let lease = &mut first.active.as_mut().unwrap().lease;
    lease.advance(ResearchPhase::Launching, 101).unwrap();
    let study_dir = study.path().join(&intent.digest().unwrap()[..16]);
    std::fs::create_dir(&study_dir).unwrap();
    std::fs::set_permissions(&study_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let intent_path = study_dir.join("intent.json");
    std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
    std::fs::set_permissions(&intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
    for part in ["journal", "dispatch", "evidence"] {
        let path = study_dir.join(part);
        std::fs::create_dir(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let studies = std::fs::File::open(&study_dir).unwrap();
    let uid = crate::syscall::geteuid();
    drop(first);
    let sealed = || crate::autotune::research::cooldown_record::sealed(&studies, uid);

    let mut restarted = coordinator();
    restarted.set_controller_cooldown(cooldown);
    let recovered = restarted.prepare_recovery(102).unwrap().run().unwrap();
    assert_eq!(recovered.terminal_code, Some("InterruptedBeforeDispatch"));
    assert!(recovered.ended_now);
    restarted.finish_recovery(Ok(recovered));
    // No worker to ask: the count is unknown, not zero.
    assert_eq!(sealed(), Some(cooldown));
    std::fs::remove_file(study_dir.join(crate::autotune::research::cooldown_record::FILE)).unwrap();
    restarted.set_retire_token_witness(Some(Box::new(|| Ok(2))));
    restarted.seal_cooldown();
    assert_eq!(sealed().unwrap().outstanding_root_tokens, Some(2));
    // The first seal stands.
    restarted.set_retire_token_witness(Some(Box::new(|| Ok(0))));
    restarted.seal_cooldown();
    assert_eq!(sealed().unwrap().outstanding_root_tokens, Some(2));

    // A worker that takes the request and never answers leaves the count unknown, and does not hold the ending.
    std::fs::remove_file(study_dir.join(crate::autotune::research::cooldown_record::FILE)).unwrap();
    let socket = campaign.path().join("worker.sock");
    let _silent = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    restarted.set_retire_token_witness(None);
    restarted.set_settlement_socket(Some(socket));
    let asked = std::time::Instant::now();
    restarted.seal_cooldown();
    assert!(asked.elapsed() < std::time::Duration::from_secs(20));
    assert_eq!(sealed(), Some(cooldown));

    // Found already finished at a later start: nothing is written into it.
    std::fs::remove_file(study_dir.join(crate::autotune::research::cooldown_record::FILE)).unwrap();
    drop(restarted);
    let mut again = coordinator();
    again.set_controller_cooldown(cooldown);
    let job = again
        .prepare_recovery(103)
        .expect("a finished campaign is looked at again");
    let found = job.run();
    assert!(!found.as_ref().is_ok_and(|found| found.ended_now));
    again.finish_recovery(found);
    assert_eq!(sealed(), None);
}
