use super::*;

#[test]
fn a_session_file_that_is_not_the_users_private_valid_file_is_refused_with_its_typed_reason() {
    let rig = Rig::new();
    let refused = |config: std::path::PathBuf, why: &'static str| {
        assert_eq!(load(&config, uid()).err(), Some(why), "{config:?}");
    };
    // Group-writable, a link, absent, another user's, and one that is not JSON.
    let writable = rig.config(|_| {});
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o660)).unwrap();
    refused(writable.clone(), "LongSessionConfigNotPrivate");
    std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o600)).unwrap();
    let link = rig.dir.path().join("link.json");
    std::os::unix::fs::symlink(&writable, &link).unwrap();
    refused(link, "LongSessionConfigUnreadable");
    refused(
        rig.dir.path().join("absent.json"),
        "LongSessionConfigUnreadable",
    );
    assert_eq!(
        load(&writable, uid() + 1).err(),
        Some("LongSessionConfigNotPrivate")
    );
    std::fs::write(&writable, b"not json").unwrap();
    refused(writable, "LongSessionConfigInvalid");
    // A key the route may not press, a phase with no script, a zero-length step, an empty route and relative paths.
    refused(
        rig.config(|v| v["script"][0]["steps"][0]["key"] = "delete".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"][1]["phase"] = "swim".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["script"][1]["phase"] = "travel".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["script"][0]["steps"][0]["at_ms"] = 2_000.into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"][0]["seconds"] = 0.into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["route"] = serde_json::json!([])),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["save_dir"] = "save".into()),
        "LongSessionConfigInvalid",
    );
    refused(
        rig.config(|v| v["extra"] = 1.into()),
        "LongSessionConfigInvalid",
    );
    // A valid one loads.
    assert!(load(&rig.config(|_| {}), uid()).is_ok());
}
