use super::*;
#[test]
fn deadline_seals_a_waiting_or_paused_campaign_without_a_client_request() {
    for paused in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let (intent, facts) = fixture();
        let mut coordinator = ResearchCoordinator::new(
            Some(dir.path().to_path_buf()),
            Some(facts.clone()),
            "BlockedHostIdentity",
        );
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent),
            },
            100,
        );
        if paused {
            send(&mut coordinator, ResearchRequest::Pause {}, 101);
        }
        coordinator.on_deadline(3_609);
        assert!(coordinator.active.is_some());
        coordinator.on_deadline(3_610);
        let status = send(&mut coordinator, ResearchRequest::Status {}, 3_610);
        assert!(status.contains("DeadlineExpired") && status.contains("blocked"));
        drop(coordinator);
        let recovered = CampaignLease::recover(
            crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
            &facts,
            3_610,
        )
        .unwrap();
        assert_eq!(recovered.phase(), ResearchPhase::Blocked);
        assert_eq!(
            recovered.block_reason(),
            Some(crate::autotune::research::CampaignBlockReason::DeadlineExpired)
        );
    }
}

#[path = "research_control_drive_tests.rs"]
mod drive_tests;
#[path = "research_control_historical_tests.rs"]
mod historical_tests;
#[path = "research_control_recovery_tests.rs"]
mod recovery_tests;
#[path = "research_control_retire_tests.rs"]
mod retire_tests;

#[test]
fn intent_without_verified_facts_never_creates_campaign_records() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, _) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        None,
        "BlockedSourceIdentity",
    );
    let response = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(response.contains("BlockedSourceIdentity"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn public_campaign_directory_is_rejected_without_writing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    let result = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(result.contains("BlockedResearchStorage"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn independent_controllers_cannot_own_the_same_campaign_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut first = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );
    let mut second = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );

    let admitted = send(
        &mut first,
        ResearchRequest::Submit {
            intent: Box::new(intent.clone()),
        },
        100,
    );
    assert!(admitted.contains("await_safe_window"));
    let refused = send(
        &mut second,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(refused.contains("CampaignAlreadyOwned"));
}

#[test]
fn cancellation_during_an_unsettled_launch_does_not_claim_restoration() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let digest = intent.digest().unwrap();
    let mut lease = CampaignLease::create(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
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
        ResearchPhase::Launching,
    ] {
        lease.advance(phase, 100).unwrap();
    }
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );
    coordinator.active = Some(ActiveCampaign {
        lease,
        intent_sha256: digest,
        deadline_unix_seconds: 3_610,
    });
    // This fixture installs an already-owned lease directly, as successful recovery would.
    coordinator.storage_blocker = None;
    coordinator.submitted = true;
    coordinator.on_deadline(3_610);
    let result = send(&mut coordinator, ResearchRequest::Cancel {}, 101);
    assert!(result.contains("CancellationNeedsExecutorSettlement"));
    assert_eq!(
        coordinator.active.as_ref().unwrap().lease.phase(),
        ResearchPhase::Launching
    );
    drop(coordinator);
    assert!(
        CampaignLease::recover(
            crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
            &facts,
            101,
        )
        .is_err()
    );
}

#[tokio::test]
async fn cleanup_preserves_a_replacement_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let server = ResearchServer::bind(dir.path(), tx).await.unwrap();
    let path = dir.path().join(SOCKET_NAME);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"keep").unwrap();
    drop(server);
    assert_eq!(std::fs::read(path).unwrap(), b"keep");
}

#[tokio::test]
async fn cleanup_stays_with_the_opened_directory_after_rename() {
    let root = tempfile::tempdir().unwrap();
    let original = root.path().join("control");
    let moved = root.path().join("moved");
    std::fs::create_dir(&original).unwrap();
    std::fs::set_permissions(&original, std::fs::Permissions::from_mode(0o700)).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    let server = ResearchServer::bind(&original, tx).await.unwrap();
    std::fs::rename(&original, &moved).unwrap();
    std::fs::create_dir(&original).unwrap();
    std::fs::write(original.join(SOCKET_NAME), b"keep").unwrap();
    drop(server);
    assert_eq!(std::fs::read(original.join(SOCKET_NAME)).unwrap(), b"keep");
    assert!(!moved.join(SOCKET_NAME).exists());
}

#[tokio::test]
async fn stale_socket_is_recovered_but_a_live_or_non_socket_path_is_preserved() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join(SOCKET_NAME);
    let old = std::os::unix::net::UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (tx, _rx) = mpsc::channel(1);
    assert!(ResearchServer::bind(dir.path(), tx.clone()).await.is_err());
    assert!(path.exists());
    drop(old);
    let server = ResearchServer::bind(dir.path(), tx.clone()).await.unwrap();
    drop(server);
    std::fs::write(&path, b"keep").unwrap();
    assert!(ResearchServer::bind(dir.path(), tx).await.is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"keep");
}

#[test]
fn an_update_seen_at_admission_is_refused_by_its_own_name() {
    let (intent, facts) = fixture();
    let mut game = facts.clone();
    game.build_id += 1;
    let mut proton = facts.clone();
    proton.tools[0].identity_sha256 = "f".repeat(64);
    for (facts, code) in [
        (game, "BlockedGameUpdate"),
        (proton, "ProtonIdentityChanged"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut coordinator = ResearchCoordinator::new(
            Some(dir.path().to_path_buf()),
            Some(facts),
            "BlockedHostIdentity",
        );
        let refused = send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent.clone()),
            },
            100,
        );
        assert!(refused.contains(code), "{refused}");
    }
}

#[cfg(feature = "wayland-probe")]
#[test]
fn a_compositor_lost_while_paused_is_still_known_after_it_reconnects() {
    use crate::autotune::research::desktop_idle::DesktopIdleObservation;
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    let observe = |coordinator: &mut ResearchCoordinator, value| {
        let recheck = std::sync::Arc::new(|| false);
        coordinator.set_desktop_idle((std::time::Instant::now(), value), recheck);
        coordinator.desktop_idle.compositor_lost
    };
    // Without a campaign there is nothing to stop.
    assert!(!observe(
        &mut coordinator,
        DesktopIdleObservation::CompositorLost
    ));
    let admitted = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(admitted.contains("await_safe_window"), "{admitted}");
    assert!(observe(
        &mut coordinator,
        DesktopIdleObservation::CompositorLost
    ));
    assert!(observe(&mut coordinator, DesktopIdleObservation::Unknown));
}
#[path = "research_control_cooldown_tests.rs"]
mod cooldown_tests;
