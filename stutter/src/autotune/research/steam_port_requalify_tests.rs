use super::*;
use crate::autotune::research::{CyberpunkInstallation, SteamUpdateStatus};

type Drift = fn(&mut CyberpunkInstallation);

fn frozen() -> (
    CyberpunkInstallation,
    crate::autotune::research::ResearchIntentV1,
) {
    let mut intent = crate::autotune::research::tests::intent();
    intent.game_executable_sha256 = "a".repeat(64);
    intent.launcher_executable_sha256 = Some("c".repeat(64));
    let installation = CyberpunkInstallation {
        app_id: intent.app_id,
        build_id: intent.build_id,
        installation_directory: "Cyberpunk 2077".into(),
        manifest_update_status: SteamUpdateStatus::NoPendingUpdateIndicated,
        manifest_sha256: "d".repeat(64),
        game_executable_sha256: Some("a".repeat(64)),
        launcher_executable_sha256: Some("c".repeat(64)),
        content_sha256: None,
        entitlement_verified: true,
        native_benchmark_verified: true,
    };
    (installation, intent)
}

#[test]
fn every_drift_of_the_frozen_installation_refuses_the_launch() {
    let (installation, intent) = frozen();
    assert!(installation_is_the_frozen_one(&installation, &intent));

    let drifts: [(&str, Drift); 7] = [
        ("app id", |i| i.app_id += 1),
        ("build id", |i| i.build_id += 1),
        ("update pending", |i| {
            i.manifest_update_status = SteamUpdateStatus::Updating;
        }),
        ("update unknown", |i| {
            i.manifest_update_status = SteamUpdateStatus::Unknown;
        }),
        ("game hash", |i| {
            i.game_executable_sha256 = Some("e".repeat(64));
        }),
        ("game hash unread", |i| i.game_executable_sha256 = None),
        ("launcher hash", |i| {
            i.launcher_executable_sha256 = Some("e".repeat(64));
        }),
    ];
    for (name, drift) in drifts {
        let mut drifted = installation.clone();
        drift(&mut drifted);
        assert!(
            !installation_is_the_frozen_one(&drifted, &intent),
            "{name} must refuse the launch"
        );
    }
    // A launcher that was frozen must still be readable; one that was never frozen is not demanded.
    let mut unreadable = installation.clone();
    unreadable.launcher_executable_sha256 = None;
    assert!(!installation_is_the_frozen_one(&unreadable, &intent));
    let mut unfrozen = intent;
    unfrozen.launcher_executable_sha256 = None;
    assert!(installation_is_the_frozen_one(&unreadable, &unfrozen));
}
