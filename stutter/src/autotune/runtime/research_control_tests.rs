use std::os::unix::fs::PermissionsExt;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;

#[tokio::test]
async fn resident_transport_authenticates_and_blocks_without_independent_host_facts() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let server = ResearchServer::bind(dir.path(), tx.clone()).await.unwrap();
    assert!(ResearchServer::bind(dir.path(), tx).await.is_err());
    let campaign_dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(campaign_dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    // A client that sends no complete request must not block other control traffic.
    let slow = tokio::net::UnixStream::connect(dir.path().join(SOCKET_NAME))
        .await
        .unwrap();
    let mut client = tokio::net::UnixStream::connect(dir.path().join(SOCKET_NAME))
        .await
        .unwrap();
    client.write_all(b"{\"verb\":\"status\"}\n").await.unwrap();
    let envelope = tokio::time::timeout(RESPONSE_TIMEOUT, rx.recv())
        .await
        .unwrap()
        .unwrap();
    let mut coordinator = ResearchCoordinator::new(
        Some(campaign_dir.path().to_path_buf()),
        None,
        "BlockedHostIdentity",
    );
    coordinator.handle(envelope, 100);
    let mut line = String::new();
    BufReader::new(client).read_line(&mut line).await.unwrap();
    let status: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        (&status["status"], &status["code"]),
        (&"idle".into(), &"BlockedHostIdentity".into())
    );
    // Audit 36 section 6.3: status says what admission waits on, and when the inventory last looked and found the host.
    assert_eq!(
        status["admission"],
        serde_json::json!({
            "blocker": "BlockedHostIdentity",
            "last_attempt_unix": null,
            "last_success_unix": null,
            "refresh_active": false,
        })
    );
    drop(slow);
    let mut submit = tokio::net::UnixStream::connect(dir.path().join(SOCKET_NAME))
        .await
        .unwrap();
    let intent = serde_json::json!({
        "schema_version": 1, "game": "cyberpunk2077", "app_id": 1091500,
        "uid": crate::syscall::geteuid(), "boot_id": "boot-1", "session_id": "11",
        "steam_client": {
            "branch": "publicbeta", "steamrt64_build_id": 1,
            "steamrt64_manifest_sha256": "e".repeat(64),
            "installed_index_sha256": "f".repeat(64), "identity_sha256": "1".repeat(64),
            "process": {
                "steam_pid": 10, "steam_start_ticks": 1,
                "webhelper_pid": 11, "webhelper_start_ticks": 2, "logged_in": true
            }
        },
        "source_sha256": "a".repeat(64), "policy_sha256": "b".repeat(64),
        "game_executable_sha256": "c".repeat(64), "build_id": 1,
        "tools": [{"source":"ge", "identity_sha256":"d".repeat(64)}],
        "factors": [], "actions": [], "issued_unix_seconds": 10,
        "deadline_unix_seconds": 3610, "max_active_seconds": 3600,
        "max_attempt_seconds": 720, "max_owned_pressure_seconds_per_study": 600,
        "max_attempts": 10, "max_evidence_bytes": 1048576,
        "desktop_research_consented": true
    });
    submit
        .write_all(
            format!(
                "{}\n",
                serde_json::json!({"verb":"submit", "intent":intent})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let envelope = tokio::time::timeout(RESPONSE_TIMEOUT, rx.recv())
        .await
        .unwrap()
        .unwrap();
    coordinator.handle(envelope, 100);
    let mut response = String::new();
    BufReader::new(submit)
        .read_line(&mut response)
        .await
        .unwrap();
    assert_eq!(
        response,
        "{\"code\":\"BlockedHostIdentity\",\"status\":\"blocked\"}\n"
    );
    let socket_dir = dir.path().to_path_buf();
    let cli = tokio::spawn(async move {
        crate::commands::research::run(crate::commands::research::ResearchClientInput {
            socket_dir: Some(socket_dir),
            action: crate::commands::research::ResearchClientAction::Status,
        })
        .await
    });
    let envelope = tokio::time::timeout(RESPONSE_TIMEOUT, rx.recv())
        .await
        .unwrap()
        .unwrap();
    coordinator.handle(envelope, 100);
    cli.await.unwrap().unwrap();
    drop(server);
    assert!(!dir.path().join(SOCKET_NAME).exists());
}

fn request(message: &ResearchRequest) -> AuthenticatedRequest {
    let (mut client, server) = std::os::unix::net::UnixStream::pair().unwrap();
    // One write: unbuffered per-token writes exhaust the socket send buffer on larger intents.
    let mut frame = serde_json::to_vec(message).unwrap();
    frame.push(b'\n');
    client.write_all(&frame).unwrap();
    receive_request(&server, crate::syscall::geteuid()).unwrap()
}

fn fixture() -> (crate::autotune::research::ResearchIntentV1, CampaignFacts) {
    use crate::autotune::research::{
        ProtonSource, ResearchGame, ResearchIntentV1, ResearchTool, SteamClientIdentity,
        SteamProcessIdentity,
    };

    let intent = ResearchIntentV1 {
        schema_version: 1,
        game: ResearchGame::Cyberpunk2077,
        app_id: 1_091_500,
        uid: crate::syscall::geteuid(),
        boot_id: "boot-1".into(),
        session_id: "11".into(),
        study_root: None,
        steam_client: SteamClientIdentity {
            branch: "publicbeta".into(),
            steamrt64_build_id: 1,
            steamrt64_manifest_sha256: "e".repeat(64),
            installed_index_sha256: "f".repeat(64),
            identity_sha256: "1".repeat(64),
            process: Some(SteamProcessIdentity {
                steam_pid: 10,
                steam_start_ticks: 1,
                webhelper_pid: 11,
                webhelper_start_ticks: 2,
                logged_in: true,
            }),
        },
        source_sha256: "a".repeat(64),
        policy_sha256: "b".repeat(64),
        game_executable_sha256: "c".repeat(64),
        launcher_executable_sha256: None,
        game_content_sha256: None,
        display_sha256: None,
        build_id: 1,
        tools: vec![ResearchTool {
            source: ProtonSource::Ge,
            identity_sha256: "d".repeat(64),
        }],
        factors: vec![],
        actions: vec![],
        issued_unix_seconds: 10,
        deadline_unix_seconds: 3_610,
        max_active_seconds: 3_600,
        max_attempt_seconds: 720,
        max_owned_pressure_seconds_per_study: 600,
        max_attempts: 10,
        max_evidence_bytes: 1_048_576,
        desktop_research_consented: true,
        child_study_sha256: None,
        confirmation_rule: None,
        long_attempt_seconds: None,
        prefix_cohort: None,
        mixed_arm_caches: false,
        prefix_init_arms: Vec::new(),
        initialization: false,
        diagnosis_cases: false,
        d2_confine_game: false,
        compile_case: None,
        native_values: Vec::new(),
        long_work_unit: None,
        obligation_plan: None,
        instrumentation: None,
        predecessor: None,
        treatment: None,
        commissioning: false,
    };
    let facts = CampaignFacts {
        study_filesystem: None,
        uid: intent.uid,
        boot_id: intent.boot_id.clone(),
        session_id: intent.session_id.clone(),
        study_root: intent.study_root,
        steam_client: intent.steam_client.clone(),
        source_sha256: intent.source_sha256.clone(),
        policy_sha256: intent.policy_sha256.clone(),
        game_executable_sha256: intent.game_executable_sha256.clone(),
        launcher_executable_sha256: intent.launcher_executable_sha256.clone(),
        game_content_sha256: intent.game_content_sha256.clone(),
        display_sha256: intent.display_sha256.clone(),
        build_id: intent.build_id,
        tools: intent.tools.clone(),
        validation_override_present: false,
        mutable_action_present: false,
    };
    (intent, facts)
}

#[test]
fn abandoned_submission_does_not_create_a_campaign() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts), "Ready");
    let message = ResearchRequest::Submit {
        intent: Box::new(intent),
    };
    let (reply, answer) = oneshot::channel();
    drop(answer);
    coordinator.handle(
        Envelope {
            request: request(&message),
            reply,
        },
        100,
    );
    assert!(!coordinator.owns_action_slot());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn cancellation_is_processed_even_when_its_requester_has_disconnected() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), Some(facts), "Ready");
    assert!(
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent)
            },
            100
        )
        .contains("await_safe_window")
    );
    let (reply, answer) = oneshot::channel();
    drop(answer);
    coordinator.handle(
        Envelope {
            request: request(&ResearchRequest::Cancel {}),
            reply,
        },
        101,
    );
    assert!(!coordinator.owns_action_slot());
    assert!(coordinator.status().contains("aborted"));
}

#[test]
fn admission_and_recovery_bind_the_observed_study_root() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (mut intent, mut facts) = fixture();
    let root = crate::autotune::research::StudyRootIdentity {
        device: 10,
        inode: 20,
    };
    facts.study_root = Some(root);
    let opened = || crate::syscall::open_dir_no_symlinks(dir.path()).unwrap();
    assert!(CampaignLease::create(opened(), intent.clone(), facts.clone(), 100, 123, 456).is_err());
    intent.study_root = Some(root);
    let lease = CampaignLease::create(opened(), intent, facts.clone(), 100, 123, 456).unwrap();
    drop(lease);
    facts.study_root = Some(crate::autotune::research::StudyRootIdentity {
        device: 10,
        inode: 21,
    });
    assert!(CampaignLease::recover(opened(), &facts, 101).is_err());
}

#[test]
fn admission_rechecks_the_study_root_after_host_facts_were_collected() {
    use std::os::unix::fs::MetadataExt;
    let campaign = tempfile::tempdir().unwrap();
    let parent = tempfile::tempdir().unwrap();
    std::fs::set_permissions(campaign.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let study = parent.path().join("study");
    std::fs::create_dir(&study).unwrap();
    std::fs::set_permissions(&study, std::fs::Permissions::from_mode(0o700)).unwrap();
    let meta = std::fs::metadata(&study).unwrap();
    let (mut intent, mut facts) = fixture();
    let root = crate::autotune::research::StudyRootIdentity {
        device: meta.dev(),
        inode: meta.ino(),
    };
    intent.study_root = Some(root);
    facts.study_root = Some(root);
    let mut coordinator =
        ResearchCoordinator::new(Some(campaign.path().to_path_buf()), Some(facts), "Ready");
    coordinator.set_study_dir(Some(study.clone()));
    std::fs::rename(&study, parent.path().join("old-study")).unwrap();
    std::fs::create_dir(&study).unwrap();
    std::fs::set_permissions(&study, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(
        send(
            &mut coordinator,
            ResearchRequest::Submit {
                intent: Box::new(intent.clone())
            },
            100
        )
        .contains("BlockedStudyStorage")
    );
    assert_eq!(std::fs::read_dir(campaign.path()).unwrap().count(), 0);
    std::fs::remove_dir(&study).unwrap();
    std::fs::rename(parent.path().join("old-study"), &study).unwrap();
    let accepted = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(accepted.contains("await_safe_window"));
}

#[test]
fn resident_status_tracks_typed_host_readiness_and_steam_login_blockers() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (_, facts) = fixture();
    let mut coordinator =
        ResearchCoordinator::new(Some(dir.path().to_path_buf()), None, "BlockedHostIdentity");
    assert!(coordinator.status().contains("BlockedHostIdentity"));
    coordinator.set_host_context(Err(crate::autotune::research::host::HostFactsError {
        code: "BlockedSteamLogin",
    }));
    assert!(coordinator.status().contains("BlockedSteamLogin"));
    coordinator.set_host_context(Ok(facts.clone()));
    let status: serde_json::Value = serde_json::from_str(&coordinator.status()).unwrap();
    assert_eq!(status["code"], "ReadyForIntent");
    assert_eq!(status["execution"], "BlockedSteamAutomation");
    assert_eq!(status["steam_authentication"], "Unverified");
    assert_eq!(status["game_entitlement"], "Unverified");
    assert_eq!(status["facts"]["source_sha256"], facts.source_sha256);
    assert!(!status.to_string().contains("/home/"));
    coordinator.set_mutable_action_present(true);
    assert!(coordinator.status().contains("BlockedMutationSlot"));
}

fn send(coordinator: &mut ResearchCoordinator, message: ResearchRequest, now: u64) -> String {
    let (reply, answer) = oneshot::channel();
    coordinator.handle(
        Envelope {
            request: request(&message),
            reply,
        },
        now,
    );
    answer.blocking_recv().unwrap()
}

#[test]
fn one_verified_intent_is_durable_pausable_cancellable_and_terminal() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );

    let accepted = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent.clone()),
        },
        100,
    );
    let accepted: serde_json::Value = serde_json::from_str(&accepted).unwrap();
    assert_eq!(accepted["status"], "ok");
    assert_eq!(accepted["phase"], "await_safe_window");
    assert_eq!(accepted["execution"], "BlockedSteamAutomation");
    assert_eq!(accepted["steam_authentication"], "Unverified");
    assert_eq!(accepted["game_entitlement"], "Unverified");
    #[cfg(feature = "wayland-probe")]
    {
        use crate::autotune::research::desktop_idle::DesktopIdleObservation;
        assert_eq!(accepted["desktop_idle_observation"], "unknown");
        assert_eq!(
            coordinator.desktop_idle_target().unwrap().1,
            facts.session_id
        );
        coordinator.set_desktop_idle(
            (
                std::time::Instant::now(),
                DesktopIdleObservation::Monitoring {
                    inhibitor_idle: true,
                    input_idle: true,
                },
            ),
            std::sync::Arc::new(|| true),
        );
        coordinator.desktop_idle.observation.0 -= Duration::from_secs(4);
        let stale: serde_json::Value = serde_json::from_str(&coordinator.status()).unwrap();
        assert_eq!(stale["desktop_idle_observation"], "unknown");
        assert_eq!(stale["execution"], "BlockedSteamAutomation");
    }

    let second = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent.clone()),
        },
        101,
    );
    assert!(second.contains("await_safe_window"));
    let mut other = intent.clone();
    other.max_attempts -= 1;
    let denied = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(other),
        },
        101,
    );
    assert!(denied.contains("SingleCampaignLimit"));

    let paused = send(&mut coordinator, ResearchRequest::Pause {}, 101);
    assert!(paused.contains("\"paused\""));
    let resumed = send(&mut coordinator, ResearchRequest::Resume {}, 102);
    assert!(resumed.contains("\"await_safe_window\""));
    let cancelled = send(&mut coordinator, ResearchRequest::Cancel {}, 103);
    assert!(cancelled.contains("\"aborted\""));
    let retried = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        103,
    );
    assert!(retried.contains("\"aborted\""));
    let status = send(&mut coordinator, ResearchRequest::Status {}, 103);
    assert!(status.contains("\"aborted\""));

    drop(coordinator);
    let recovered = CampaignLease::recover(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        &facts,
        103,
    )
    .unwrap();
    assert_eq!(recovered.phase(), ResearchPhase::Aborted);
    drop(recovered);

    let mut restarted = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    let status = send(&mut restarted, ResearchRequest::Status {}, 103);
    assert!(status.contains("UnsafeToResume"));
}

#[test]
fn cancellation_retries_terminal_transition_after_restoring_was_persisted() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );
    let accepted = send(
        &mut coordinator,
        ResearchRequest::Submit {
            intent: Box::new(intent),
        },
        100,
    );
    assert!(accepted.contains("await_safe_window"));

    // Fail only the terminal append, after Restoring has been committed.
    coordinator
        .active
        .as_mut()
        .unwrap()
        .lease
        .fail_transition_to_for_test(ResearchPhase::Aborted);
    let first = send(&mut coordinator, ResearchRequest::Cancel {}, 101);
    assert!(first.contains("CancellationPersistenceFailed"));
    assert_eq!(
        coordinator
            .active
            .as_ref()
            .map(|active| active.lease.phase()),
        Some(ResearchPhase::Restoring)
    );

    let retry = send(&mut coordinator, ResearchRequest::Cancel {}, 102);
    assert!(retry.contains("\"aborted\""));
    assert!(coordinator.active.is_none());
    let recovered = CampaignLease::recover(
        crate::syscall::open_dir_no_symlinks(dir.path()).unwrap(),
        &facts,
        102,
    )
    .unwrap();
    assert_eq!(recovered.phase(), ResearchPhase::Aborted);
}

#[path = "research_control_followup_tests.rs"]
mod followup;

#[path = "research_control_reboot_tests.rs"]
mod reboot_handoff;

/// A52-04: a campaign for the final result writes no lease, and so asks for no launch, on an unqualified deployment.
#[test]
fn only_a_commissioning_campaign_is_admitted_on_an_unqualified_deployment() {
    let campaign_dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(campaign_dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut coordinator = ResearchCoordinator::new(
        Some(campaign_dir.path().to_path_buf()),
        None,
        "BlockedHostIdentity",
    );
    let mut intent = fixture().0;
    let digest = intent.digest().unwrap();
    assert_eq!(
        coordinator.deployment_refusal(&intent, &digest),
        None,
        "off in tests"
    );
    coordinator.launch_gate_enforced = true;
    assert_eq!(
        coordinator.deployment_refusal(&intent, &digest),
        Some("BlockedDeploymentUnqualified"),
        "nothing to judge is not qualified"
    );
    intent.commissioning = true;
    assert_eq!(coordinator.deployment_refusal(&intent, &digest), None);
    intent.long_attempt_seconds = Some(1_200);
    assert_eq!(
        coordinator.deployment_refusal(&intent, &digest),
        Some("BlockedCommissioningScope")
    );

    // Through submission: refused with no lease written, so nothing can be launched from it.
    let (intent, facts) = fixture();
    let mut coordinator = ResearchCoordinator::new(
        Some(campaign_dir.path().to_path_buf()),
        Some(facts),
        "Ready",
    );
    coordinator.launch_gate_enforced = true;
    let submit = ResearchRequest::Submit {
        intent: Box::new(intent),
    };
    assert!(send(&mut coordinator, submit, 100).contains("BlockedDeploymentUnqualified"));
    assert!(!coordinator.owns_action_slot());
    assert_eq!(std::fs::read_dir(campaign_dir.path()).unwrap().count(), 0);
}
