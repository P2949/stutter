//! Assembles the production attempt host from the frozen intent and declared, independently
//! produced inputs. Construction qualifies first and fails closed: any identity that does not
//! match the frozen intent, a tool the intent names but no installation supplies, an unproven
//! entitlement, or a pending game update refuses to build a host. The built host still launches
//! only inside a qualified safe window and only through the authenticated transient launcher;
//! this constructor grants no launch authority and is not yet installed by the resident session.

use std::{path::PathBuf, time::Duration};

use super::{
    ProtonSource, ResearchIntentV1, ResearchTool, SteamClientIdentity, SteamUpdateStatus,
    driver::AttemptHost,
    launch_txn::{UnitState, UserManagerPort},
    native_probe::NativeResultProbe,
    native_source::{AttestedNativeSource, GameFacts},
    owned_cleanup::ProcfsTerminator,
    recovery_gather::CompletionWitness,
    settlement::owned_process_tree_settled,
    steam_host::SteamAttemptHost,
    steam_inventory::CyberpunkInstallation,
    steam_port::{PrepareRequest, ProductionSteamPort, TransientLauncher},
};

type FactsFactory = Box<dyn Fn() -> Box<dyn GameFacts + Send> + Send>;
type UnitObserver = Box<dyn FnMut(&str) -> anyhow::Result<UnitState> + Send>;
type InvocationObserver = Box<dyn FnMut(&str) -> anyhow::Result<Option<String>> + Send>;
type TokenCount = Box<dyn FnMut() -> anyhow::Result<usize> + Send>;
type RestoredCheck = Box<dyn FnMut() -> anyhow::Result<bool> + Send>;
/// The exact installed directory the Steam inventory reports for a frozen tool identity.
pub type InstalledToolPaths = Box<dyn Fn(&ResearchTool) -> Option<PathBuf> + Send>;

/// Re-discover Steam's inventory and return the running client identity together with a lookup
/// of each frozen tool's exact installed directory. Production inputs come from here so that a
/// host is qualified against the same inventory check dispatch repeats at launch.
pub fn inventory_lookup(
    steamapps: &std::path::Path,
    proton_manifest: &std::path::Path,
    uid: u32,
) -> anyhow::Result<(Option<SteamClientIdentity>, InstalledToolPaths)> {
    let libraries = super::discover_steam_libraries(steamapps, uid)?;
    let inventory = super::inspect_proton_inventory(proton_manifest, steamapps, &libraries, uid)?;
    let client = inventory.steam_client.clone();
    Ok((
        client,
        Box::new(move |tool| {
            inventory
                .eligible_path(tool)
                .map(std::path::Path::to_path_buf)
        }),
    ))
}

/// Everything the host needs that the intent alone cannot supply. Each is produced by an
/// independent source (Steam inventory, the user manager, procfs, the worker's read-only query).
pub struct ProductionHostInputs {
    pub study_compat_data: PathBuf,
    pub study_root: PathBuf,
    pub steamapps: PathBuf,
    pub proton_manifest: PathBuf,
    pub proc_root: PathBuf,
    pub tools: Vec<(ProtonSource, PathBuf)>,
    pub installation: CyberpunkInstallation,
    /// The Steam client the inventory observed, and the inventory's exact path per frozen tool.
    pub observed_steam_client: Option<SteamClientIdentity>,
    pub installed_tool_path: InstalledToolPaths,
    pub results_for: super::native_probe::ResultsFor,
    /// Builds an independent game observer; called once for the native source and once for the
    /// process-tree witness so neither shares state with the other.
    pub facts: FactsFactory,
    pub manager: Box<dyn UserManagerPort + Send>,
    pub prepare: PrepareRequest,
    pub unit_state: UnitObserver,
    pub unit_invocation: InvocationObserver,
    pub outstanding_worker_tokens: TokenCount,
    pub transactions_restored: RestoredCheck,
}

fn qualify(intent: &ResearchIntentV1, inputs: &ProductionHostInputs) -> anyhow::Result<()> {
    intent.validate()?;
    let installation = &inputs.installation;
    anyhow::ensure!(
        intent.uid == crate::syscall::geteuid() && installation.app_id == intent.app_id,
        "BlockedHostIdentity: the frozen intent is for another user or game"
    );
    anyhow::ensure!(
        installation.build_id == intent.build_id
            && intent
                .game_content_sha256
                .as_ref()
                .is_none_or(|expected| installation.content_sha256.as_ref() == Some(expected))
            && installation.game_executable_sha256.as_deref()
                == Some(intent.game_executable_sha256.as_str()),
        "BlockedGameUpdate: the installed game differs from the frozen intent"
    );
    anyhow::ensure!(
        installation.entitlement_verified,
        "BlockedHostIdentity: entitlement is not verified"
    );
    anyhow::ensure!(
        installation.manifest_update_status == SteamUpdateStatus::NoPendingUpdateIndicated,
        "BlockedGameUpdate: a game update is pending or its state is unknown"
    );
    anyhow::ensure!(
        inputs.observed_steam_client.as_ref() == Some(&intent.steam_client)
            && intent.steam_client.process.is_some(),
        "BlockedHostIdentity: the running Steam client differs from the frozen identity"
    );
    for tool in &intent.tools {
        let supplied = inputs
            .tools
            .iter()
            .find(|(source, _)| *source == tool.source)
            .map(|(_, path)| path)
            .ok_or_else(|| {
                // The inventory lists a tool only when its identity still matches, so a changed build is
                // an absent one here.
                anyhow::anyhow!("ProtonIdentityChanged: a frozen tool has no eligible installation")
            })?;
        // The exact frozen identity must live at exactly the supplied directory; a swapped or
        // drifted mapping is refused here and again at dispatch.
        anyhow::ensure!(
            (inputs.installed_tool_path)(tool).as_ref() == Some(supplied),
            "ProtonIdentityChanged: an installed tool differs from its frozen identity or location"
        );
    }
    anyhow::ensure!(
        inputs
            .tools
            .iter()
            .all(|(source, _)| intent.tools.iter().any(|tool| tool.source == *source)),
        "BlockedHostIdentity: an installed tool is outside the frozen set"
    );
    Ok(())
}

/// Free bytes the study filesystem must keep before any game launch (shader caches, logs, results).
const MIN_FREE_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// The free bytes judged against [`MIN_FREE_BYTES`]: none once less than a tenth of the filesystem
/// is free, so the stricter of the two reserves applies.
fn free_for_reserve(space: crate::syscall::DiskSpace) -> u64 {
    if space.free_bytes < space.total_bytes / 10 {
        0
    } else {
        space.free_bytes
    }
}

#[cfg(test)]
mod reserve_tests {
    use super::{MIN_FREE_BYTES, free_for_reserve};
    use crate::syscall::DiskSpace;

    #[test]
    fn the_stricter_of_the_fixed_and_the_tenth_reserve_applies() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let ok = |free, total| {
            free_for_reserve(DiskSpace {
                free_bytes: free * GIB,
                total_bytes: total * GIB,
            }) >= MIN_FREE_BYTES
        };
        // A large filesystem: the tenth is the stricter one.
        assert!(!ok(89, 900));
        assert!(ok(90, 900));
        // A small one: the fixed reserve is.
        assert!(!ok(19, 100));
        assert!(ok(20, 100));
    }
}

/// The exact `journalctl` the host configuration names for the GPU health guard.
const JOURNALCTL_ENV: &str = "STUTTER_JOURNALCTL";

pub fn build_production_host(
    intent: &ResearchIntentV1,
    inputs: ProductionHostInputs,
) -> anyhow::Result<Box<dyn AttemptHost + Send>> {
    build_guarded_host(intent, inputs, std::env::var_os(JOURNALCTL_ENV))
}

fn build_guarded_host(
    intent: &ResearchIntentV1,
    inputs: ProductionHostInputs,
    journalctl: Option<std::ffi::OsString>,
) -> anyhow::Result<Box<dyn AttemptHost + Send>> {
    qualify(intent, &inputs)?;
    let ProductionHostInputs {
        study_compat_data,
        study_root,
        steamapps,
        proton_manifest,
        proc_root,
        tools,
        installation,
        results_for,
        facts,
        observed_steam_client: _,
        installed_tool_path: _,
        manager,
        prepare,
        unit_state,
        unit_invocation,
        outstanding_worker_tokens,
        transactions_restored,
    } = inputs;
    let source = AttestedNativeSource::new(facts(), installation, intent.tools.clone(), intent.uid);
    let initial = intent
        .tools
        .first()
        .map_or_else(PathBuf::new, |tool| results_for(tool.source));
    let probe = NativeResultProbe::per_arm(results_for, initial, intent.uid, source);
    let mut tree_facts = facts();
    let cleanup = ProcfsTerminator::new(facts(), proc_root.clone(), Duration::from_secs(10));
    let witness = CompletionWitness {
        unit_state,
        unit_invocation,
        process_tree_settled: Box::new(move |dir, context| {
            owned_process_tree_settled(dir, context, &proc_root, &mut *tree_facts)
        }),
        outstanding_worker_tokens,
        transactions_restored,
    };
    let study_root_for_health = study_root.clone();
    let port = ProductionSteamPort::new(
        study_compat_data,
        study_root,
        steamapps,
        proton_manifest,
        intent.steam_client.clone(),
        tools,
        probe,
    )
    .with_transient_launcher(TransientLauncher { manager, prepare })
    .with_settlement_witness(Box::new(witness))
    .with_owned_terminator(Box::new(cleanup))
    .with_settle_window(Duration::from_secs(
        super::driver_attempts::SETTLE_WINDOW_SECONDS,
    ))
    .with_campaign_dir(intent.digest()?[..16].to_owned())
    .with_disk_reserve(MIN_FREE_BYTES, |path| {
        crate::syscall::statvfs(path).map(free_for_reserve)
    });
    // The host configuration names the exact `journalctl`. Without a trusted probe no host is
    // built: a live launch is never possible without the GPU health guard.
    let journalctl = journalctl.ok_or_else(|| anyhow::anyhow!("BlockedGpuHealthProbeMissing"))?;
    let gate = super::gpu_qualification::production_gate(&study_root_for_health);
    let mut probe = super::gpu_health::JournalGpuResetProbe::trusted(PathBuf::from(journalctl))?;
    if let Some(bdf) = super::gpu_qualification::sole_amd_bdf() {
        probe = probe.with_gpu_bdf(bdf);
    }
    let port = port
        .with_gpu_reset_probe(Box::new(probe), study_root_for_health)
        .with_gpu_qualification(gate);
    // Long attempts are played by a `LongSessionDriver`. With the operator's session file (the environment variable names
    // it) the driver is the isolated-session route driver, which sends nothing until the game's own seat is attested; a
    // file that is named but not valid fails the build of the host rather than falling back. Without one this build has no
    // driver, so a long attempt fails with the typed `BlockedNoLongSessionDriver` (never run on the benchmark). Every other
    // attempt is untouched.
    let driver: Box<dyn super::long_receipt::LongSessionDriver + Send> =
        match std::env::var_os(super::route_driver::long_session_input::ENV) {
            Some(path) => Box::new(
                super::route_driver::long_session_input::driver_from(
                    std::path::Path::new(&path),
                    intent.uid,
                )
                .map_err(|code| anyhow::anyhow!(code))?,
            ),
            None => Box::new(super::route_driver::RouteDriver::new(
                super::route_driver::UnavailableInput,
                Vec::new(),
                Box::new(|| 0),
            )),
        };
    let mut host = super::long_host::LongAttemptHost::new(SteamAttemptHost::new(port), driver);
    if let Some(provider) = super::scene_witness::provider() {
        host = host.with_scene(provider);
    }
    Ok(Box::new(host))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::autotune::research::{
        launch_txn::SendError, native_source::Sighting, user_launcher::UserLaunchRequest,
    };

    struct Facts;
    impl GameFacts for Facts {
        fn sight(&mut self) -> anyhow::Result<Sighting> {
            Ok(Sighting::None)
        }
        fn settings_sha256(&mut self) -> anyhow::Result<String> {
            Ok("c".repeat(64))
        }
        fn now_unix_nanos(&mut self) -> anyhow::Result<u128> {
            Ok(1)
        }
    }

    struct Manager;
    impl UserManagerPort for Manager {
        fn send_start(
            &mut self,
            _: &UserLaunchRequest,
            _permit: &mut crate::autotune::research::launch_txn::LaunchPermit,
        ) -> Result<(), SendError> {
            panic!("construction must never send a launch request")
        }
        fn unit_state(&mut self, _: &str) -> anyhow::Result<UnitState> {
            Ok(UnitState::Absent)
        }
        fn proves_never_executable(&mut self, _: &str) -> anyhow::Result<bool> {
            Ok(false)
        }
    }

    fn intent() -> ResearchIntentV1 {
        let mut intent = crate::autotune::research::tests::intent();
        intent.uid = crate::syscall::geteuid();
        intent.game_executable_sha256 = "a".repeat(64);
        intent.tools.push(ResearchTool {
            source: ProtonSource::ValveStable,
            identity_sha256: "b".repeat(64),
        });
        intent
    }

    fn inputs(intent: &ResearchIntentV1) -> ProductionHostInputs {
        let paths: Vec<(ResearchTool, PathBuf)> = intent
            .tools
            .iter()
            .enumerate()
            .map(|(index, tool)| (tool.clone(), PathBuf::from(format!("/t/{index}"))))
            .collect();
        let installed = paths.clone();
        ProductionHostInputs {
            study_compat_data: "/s".into(),
            study_root: "/study".into(),
            steamapps: "/a".into(),
            proton_manifest: "/m".into(),
            proc_root: "/proc".into(),
            tools: paths
                .iter()
                .map(|(tool, path)| (tool.source, path.clone()))
                .collect(),
            observed_steam_client: Some(intent.steam_client.clone()),
            installed_tool_path: Box::new(move |tool| {
                installed
                    .iter()
                    .find(|(known, _)| {
                        known.source == tool.source && known.identity_sha256 == tool.identity_sha256
                    })
                    .map(|(_, path)| path.clone())
            }),
            installation: CyberpunkInstallation {
                app_id: intent.app_id,
                build_id: intent.build_id,
                installation_directory: "x".into(),
                manifest_update_status: SteamUpdateStatus::NoPendingUpdateIndicated,
                manifest_sha256: "d".repeat(64),
                game_executable_sha256: Some(intent.game_executable_sha256.clone()),
                launcher_executable_sha256: None,
                content_sha256: None,
                entitlement_verified: true,
                native_benchmark_verified: false,
            },
            results_for: Box::new(|_| "/results".into()),
            facts: Box::new(|| Box::new(Facts)),
            manager: Box::new(Manager),
            prepare: Box::new(|_, _| anyhow::bail!("preparation must not run at construction")),
            unit_state: Box::new(|_| Ok(UnitState::Absent)),
            unit_invocation: Box::new(|_| Ok(None)),
            outstanding_worker_tokens: Box::new(|| Ok(0)),
            transactions_restored: Box::new(|| Ok(true)),
        }
    }

    /// Any root-owned, non-writable regular file stands in for the store `journalctl`.
    fn trusted_probe() -> Option<std::ffi::OsString> {
        [
            "/usr/bin/true",
            "/bin/true",
            "/run/current-system/sw/bin/true",
        ]
        .into_iter()
        .find(|path| std::path::Path::new(path).exists())
        .map(Into::into)
    }

    #[test]
    fn a_host_is_never_built_without_a_trusted_gpu_health_probe() {
        let intent = intent();
        for probe in [
            None,
            Some("journalctl".into()),
            Some("/nonexistent/journalctl".into()),
            // A file this user owns (and could rewrite) is not a trusted probe.
            Some(std::env::current_exe().unwrap().into_os_string()),
        ] {
            let error = build_guarded_host(&intent, inputs(&intent), probe.clone())
                .err()
                .unwrap_or_else(|| panic!("must refuse {probe:?}"));
            let _ = error;
        }
        let missing = build_guarded_host(&intent, inputs(&intent), None)
            .err()
            .unwrap();
        assert!(missing.to_string().contains("BlockedGpuHealthProbeMissing"));
    }
    #[test]
    fn a_matching_intent_builds_a_host_that_is_not_yet_in_a_safe_window() {
        let intent = intent();
        let mut host = build_guarded_host(&intent, inputs(&intent), trusted_probe()).unwrap();
        // Construction sent nothing, prepared nothing, and no idle window has been observed.
        assert!(!host.safe_window());
    }

    #[test]
    fn any_identity_or_tool_mismatch_refuses_to_build() {
        let base = intent();
        let cases: [fn(&mut ProductionHostInputs); 9] = [
            // Two valid source labels with swapped installation paths are refused.
            |i| {
                let first = i.tools[0].1.clone();
                i.tools[0].1 = i.tools[1].1.clone();
                i.tools[1].1 = first;
            },
            |i| i.observed_steam_client = None,
            |i| i.installation.build_id += 1,
            |i| i.installation.game_executable_sha256 = Some("b".repeat(64)),
            |i| i.installation.entitlement_verified = false,
            |i| i.installation.manifest_update_status = SteamUpdateStatus::Updating,
            |i| i.installation.manifest_update_status = SteamUpdateStatus::Unknown,
            |i| {
                i.tools.pop();
            },
            |i| i.tools.push((ProtonSource::Em, "/t".into())),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for mutate in cases {
            let mut broken = inputs(&base);
            mutate(&mut broken);
            let error = build_guarded_host(&base, broken, trusted_probe())
                .err()
                .expect("must refuse")
                .to_string();
            seen.insert(error.split(':').next().unwrap_or_default().to_owned());
        }
        // Drift is named for what moved, so the report can say GameUpdated or ProtonUpdated (PLAN.md 10).
        assert_eq!(
            seen.into_iter().collect::<Vec<_>>(),
            [
                "BlockedGameUpdate",
                "BlockedHostIdentity",
                "ProtonIdentityChanged"
            ]
        );
        let mut other_owner = base.clone();
        other_owner.uid = crate::syscall::geteuid() + 1;
        assert!(build_guarded_host(&other_owner, inputs(&other_owner), trusted_probe()).is_err());
    }
    /// The funnel's real host construction takes up the provider the build supplies, so a fixture capability and its
    /// observations reach the host through the same door a real witness would, and an absent one leaves none.
    #[test]
    fn the_host_takes_up_the_provider_the_build_supplies() {
        use crate::autotune::research::{
            long_receipt::SessionProcess,
            scene_witness::{SceneObservation, SceneProvider, tests_support},
        };
        struct Fixture;
        impl SceneProvider for Fixture {
            fn kind(&self) -> &str {
                "fixture"
            }
            fn observe(&mut self, _: SessionProcess, _: u64) -> Vec<SceneObservation> {
                Vec::new()
            }
        }
        let made = std::rc::Rc::new(std::cell::Cell::new(0u32));
        let counter = made.clone();
        let intent = intent();
        build_guarded_host(&intent, inputs(&intent), trusted_probe()).unwrap();
        assert_eq!(made.get(), 0, "no provider is made when none is installed");
        tests_support::install_provider(Some((
            "fixture",
            Box::new(move || {
                counter.set(counter.get() + 1);
                Box::new(Fixture)
            }),
        )));
        build_guarded_host(&intent, inputs(&intent), trusted_probe()).unwrap();
        tests_support::install_provider(None);
        assert_eq!(
            made.get(),
            1,
            "the host asked the build for its provider once"
        );
    }
}
