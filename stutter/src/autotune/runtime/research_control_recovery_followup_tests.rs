use super::*;
#[test]
fn restart_waits_for_existing_actions_and_expires_a_safe_boundary() {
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
    let mut restarted = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    restarted.set_mutable_action_present(true);
    assert!(restarted.prepare_recovery(3_610).is_none());
    restarted.set_mutable_action_present(false);
    let job = restarted.prepare_recovery(3_610).unwrap();
    restarted.finish_recovery(job.run());
    restarted.on_deadline(3_610);
    assert!(send(&mut restarted, ResearchRequest::Status {}, 3_610).contains("DeadlineExpired"));
    assert!(!restarted.owns_action_slot());
}

#[tokio::test]
async fn resident_schedules_recovery_without_driving_it_from_the_client() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let (intent, facts) = fixture();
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
    ] {
        lease.advance(phase, 100).unwrap();
    }
    drop(lease);
    let mut coordinator = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts),
        "BlockedHostIdentity",
    );
    let runtime = crate::autotune::runtime::AutotuneRuntime::new(
        crate::autotune::runtime::AutotuneRuntimeConfig::observe(None, None, None),
    );
    let (sender, mut receiver) = mpsc::channel(1);
    crate::autotune::runtime::session::schedule_research_recovery(
        &mut coordinator,
        &runtime,
        101,
        &sender,
    );
    assert!(coordinator.owns_action_slot());
    let result = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
        .await
        .unwrap()
        .unwrap();
    coordinator.finish_recovery(result);
    assert_eq!(
        coordinator.active.as_ref().unwrap().lease.phase(),
        ResearchPhase::AwaitSafeWindow
    );
    assert!(!runtime.has_active_experiment());
}

#[test]
fn changed_context_discards_recovery_without_mutating_the_journal() {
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
    let count = std::fs::read_dir(dir.path()).unwrap().count();
    let mut restarted = ResearchCoordinator::new(
        Some(dir.path().to_path_buf()),
        Some(facts.clone()),
        "BlockedHostIdentity",
    );
    let result = restarted.prepare_recovery(101).unwrap().run();
    restarted.set_host_context(Err(crate::autotune::research::host::HostFactsError {
        code: "BlockedSteamClientIdentity",
    }));
    restarted.finish_recovery(result);
    assert!(restarted.owns_action_slot());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 101).contains("UnsafeToResume"));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), count);
    restarted.set_host_context(Ok(facts));
    let retry = restarted.prepare_recovery(102).unwrap();
    restarted.finish_recovery(retry.run());
    assert!(send(&mut restarted, ResearchRequest::Status {}, 102).contains("await_safe_window"));
}

#[test]
fn prelaunch_recovery_restores_a_profile_or_retains_ownership_if_unproven() {
    use crate::autotune::research::{
        ProtonSource,
        profile_applier::{StudySettingsFile, apply, pending_edit, ray_tracing_off},
        session_host::arm_prefix_paths,
    };
    for tamper in [false, true] {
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
        for name in ["journal", "dispatch", "evidence"] {
            let dir = child.join(name);
            std::fs::create_dir(&dir).unwrap();
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let intent_path = child.join("intent.json");
        std::fs::write(&intent_path, serde_json::to_vec(&intent).unwrap()).unwrap();
        std::fs::set_permissions(intent_path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let study_root = std::fs::canonicalize(study.path()).unwrap();
        let settings = arm_prefix_paths(&study_root, ProtonSource::Ge).2;
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        let original = br#"{"version":1,"data":[{"group_name":"/graphics/raytracing","options":[{"name":"RayTracing","type":"bool","value":true},{"name":"RayTracedReflections","type":"bool","value":true},{"name":"RayTracedSunShadows","type":"bool","value":true},{"name":"RayTracedLocalShadows","type":"bool","value":true},{"name":"RayTracedPathTracing","type":"bool","value":false}]}]}"#;
        std::fs::write(&settings, original).unwrap();
        let file = StudySettingsFile::new(&study_root, settings.clone(), crate::syscall::geteuid())
            .unwrap();
        apply(&file, &ray_tracing_off(), false).unwrap();
        if tamper {
            std::fs::write(&settings, b"external change").unwrap();
        }
        drop(first);
        let mut restarted =
            ResearchCoordinator::new(Some(campaign.path().to_path_buf()), Some(facts), "Ready");
        restarted.set_study_dir(Some(study.path().to_path_buf()));
        let result = restarted.prepare_recovery(101).unwrap().run();
        assert_eq!(result.is_err(), tamper);
        if tamper {
            assert_eq!(std::fs::read(&settings).unwrap(), b"external change");
            assert!(pending_edit(&settings));
        } else {
            assert_eq!(std::fs::read(&settings).unwrap(), original);
            assert!(!pending_edit(&settings));
        }
        restarted.finish_recovery(result);
        assert!(restarted.owns_action_slot());
    }
}
