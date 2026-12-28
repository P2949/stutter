use super::*;

#[test]
fn arm_cache_directories_are_private_and_reject_linked_cache_roots() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let study = tempfile::tempdir().unwrap();
    std::fs::set_permissions(study.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let metadata = std::fs::metadata(study.path()).unwrap();
    let slot = test_slot(crate::autotune::research::ProtonSource::Ge);
    let mut intent = super::super::super::tests::intent();
    intent.study_root = Some(crate::autotune::research::StudyRootIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    });
    let context = DispatchContextV1 {
        schema_version: 1,
        intent,
        slot: slot.clone(),
        tickets: Default::default(),
        spec: crate::autotune::research::dispatch_context::ArmSpec {
            tool_dir: "/tools/ge".into(),
            study_compat_data: study.path().join("compatdata/ge"),
            arm_env: Default::default(),
            steamapps: "/steam/steamapps".into(),
            proton_manifest: "/manifest".into(),
        },
    };
    let port = ProductionSteamPort::new(
        study.path().join("compatdata"),
        study.path().to_path_buf(),
        "/steam/steamapps".into(),
        "/manifest".into(),
        context.intent.steam_client.clone(),
        vec![],
        Probe,
    );
    port.ensure_arm_cache_tree(&slot, &context).unwrap();
    for name in ["dxvk", "mesa", "gl", "xdg", "shader", "media", "transcoded"] {
        let path = study.path().join("cache/ge").join(name);
        let meta = std::fs::symlink_metadata(path).unwrap();
        assert!(meta.is_dir());
        assert_eq!(meta.mode() & 0o077, 0);
    }

    let outside = tempfile::tempdir().unwrap();
    let linked = tempfile::tempdir().unwrap();
    std::fs::set_permissions(linked.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    std::os::unix::fs::symlink(outside.path(), linked.path().join("cache")).unwrap();
    let metadata = std::fs::metadata(linked.path()).unwrap();
    let mut intent = context.intent.clone();
    intent.study_root = Some(crate::autotune::research::StudyRootIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    });
    let linked_context = DispatchContextV1 {
        intent,
        spec: crate::autotune::research::dispatch_context::ArmSpec {
            study_compat_data: linked.path().join("compatdata/ge"),
            ..context.spec.clone()
        },
        ..context
    };
    let linked_port = ProductionSteamPort::new(
        linked.path().join("compatdata"),
        linked.path().to_path_buf(),
        "/steam/steamapps".into(),
        "/manifest".into(),
        linked_context.intent.steam_client.clone(),
        vec![],
        Probe,
    );
    assert!(
        linked_port
            .ensure_arm_cache_tree(&slot, &linked_context)
            .is_err()
    );
    assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
}

#[test]
fn a_settings_script_in_the_study_prefix_refuses_the_arm_without_being_read() {
    use crate::autotune::research::dispatcher::ensure_no_prefix_settings_script;
    let prefix = tempfile::tempdir().unwrap();
    ensure_no_prefix_settings_script(prefix.path()).unwrap();
    ensure_no_prefix_settings_script(&prefix.path().join("missing")).unwrap();
    // The prefix, a parent of it or its `pfx` being a link is refused, even a broken one.
    let elsewhere = prefix.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    let linked = prefix.path().join("linked");
    std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
    assert!(ensure_no_prefix_settings_script(&linked).is_err());
    assert!(ensure_no_prefix_settings_script(&linked.join("arm")).is_err());
    let half = prefix.path().join("half");
    std::fs::create_dir(&half).unwrap();
    std::os::unix::fs::symlink("/nonexistent", half.join("pfx")).unwrap();
    assert!(ensure_no_prefix_settings_script(&half).is_err());
    std::fs::remove_file(half.join("pfx")).unwrap();
    std::fs::create_dir(half.join("pfx")).unwrap();
    ensure_no_prefix_settings_script(&half).unwrap();
    std::os::unix::fs::symlink("/nonexistent", prefix.path().join("user_settings.py")).unwrap();
    assert!(ensure_no_prefix_settings_script(prefix.path()).is_err());
    std::fs::remove_file(prefix.path().join("user_settings.py")).unwrap();
    std::fs::write(prefix.path().join("user_settings.py"), "raise SystemExit\n").unwrap();
    assert!(ensure_no_prefix_settings_script(prefix.path()).is_err());
}
