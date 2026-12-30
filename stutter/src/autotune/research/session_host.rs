//! Builds the resident session's production attempt host from real, independently inspected
//! sources: the study prefix, Steam's inventory and installation manifest, the authenticated user
//! manager, the privileged worker's read-only token count, and procfs. Every input that cannot be
//! produced is an error, so an incomplete host is never built.
//!
//! The paths derived inside the Wine prefix and the game's executable location below are
//! assumptions that have not been checked against a real Cyberpunk-under-Proton launch. They are
//! named, documented and fail closed: a missing or different file refuses to build, or makes the
//! observer report a mismatch, and never lets an attempt proceed.

use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use super::{
    CyberpunkInstallation, ProtonSource, ResearchIntentV1, discover_cyberpunk_installation,
    discover_steam_libraries,
    driver::AttemptHost,
    game_facts::ProcfsGameFacts,
    launch_txn::UnitState,
    native_source::GameFacts,
    prefix::verify_study_compatdata,
    production_host::{ProductionHostInputs, build_production_host, inventory_lookup},
    recovery_gather::RecoveryWitnesses,
    settlement::owned_process_tree_settled,
    user_launcher::{VerifiedSessionEnvironment, prepare_from_host},
    user_manager::VerifiedUserManager,
    user_manager_port::{DbusUserManagerPort, ReauthenticatingBus},
};
use crate::daemon::privilege::UnixSocketPrivilegedActionService;

/// Where the game's executable sits under the Steam installation directory (unverified).
const GAME_EXECUTABLE: &str = "bin/x64/Cyberpunk2077.exe";
/// The Wine user profile inside the study prefix (unverified for Proton prefixes).
const PREFIX_USER: &str = "pfx/drive_c/users/steamuser";
/// The native benchmark results directory under the Wine profile (unverified).
const BENCHMARK_RESULTS: &str = "Documents/CD Projekt Red/Cyberpunk 2077/benchmarkResults";
/// The game's user settings file under the Wine profile (unverified).
const USER_SETTINGS: &str = "AppData/Local/CD Projekt Red/Cyberpunk 2077/UserSettings.json";

/// The configured sources the session already has.
#[derive(Clone)]
pub struct SessionHostSources {
    pub study_dir: PathBuf,
    pub steamapps: PathBuf,
    pub proton_manifest: PathBuf,
    pub worker_socket: Option<PathBuf>,
}

/// The study `compatdata` root; each Proton arm owns one private directory directly below it.
pub fn compat_root(study_dir: &Path) -> PathBuf {
    study_dir.join("compatdata")
}

/// The arm's settings file as the directory it is confined to and its path below that directory.
fn arm_settings(study_dir: &Path, arm: ProtonSource) -> (PathBuf, String) {
    let (compat, _, _) = arm_prefix_paths(study_dir, arm);
    (compat, format!("{PREFIX_USER}/{USER_SETTINGS}"))
}

/// The directories one arm's own prefix places the game's native files in. Steam's data path for the
/// arm is `compatdata/<arm>` (the dispatcher substitutes it), and Proton creates its prefix directly
/// below it, so the profile is `compatdata/<arm>/pfx/…` with no application-id directory. Arms never
/// share a prefix, results directory or settings file.
pub fn arm_prefix_paths(study_dir: &Path, arm: ProtonSource) -> (PathBuf, PathBuf, PathBuf) {
    let compat = compat_root(study_dir).join(arm.dir_name());
    let profile = compat.join(PREFIX_USER);
    (
        compat,
        profile.join(BENCHMARK_RESULTS),
        profile.join(USER_SETTINGS),
    )
}

/// Create the arm's private directory (owner-only) if it does not exist yet. An existing one is left
/// untouched and verified by the caller.
fn prepare_arm_dir(dir: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// The authentication observation and settlement use: this boot's user manager and the active graphical session, never a
/// running Steam client or an eligible tool. Steam restarting, signing out or updating must not leave a started attempt
/// unobservable; only the launch send authenticates through `manager_authenticator`.
fn observation_authenticator(
    intent: &ResearchIntentV1,
) -> impl FnMut() -> anyhow::Result<VerifiedUserManager> + use<> {
    let intent = intent.clone();
    move || {
        let mut present = intent.clone();
        present.boot_id = crate::telemetry::identity::read_boot_id()?;
        present.session_id = super::host::active_wayland_session(crate::syscall::geteuid())?;
        let session = VerifiedSessionEnvironment::inspect_present(&present)?;
        VerifiedUserManager::inspect(&session, &present)
    }
}

/// The launch authentication: the frozen Steam client, tools and session, freshly re-attested.
fn manager_authenticator(
    intent: &ResearchIntentV1,
    steamapps: &Path,
    manifest: &Path,
) -> impl FnMut() -> anyhow::Result<VerifiedUserManager> + use<> {
    let (intent, steamapps, manifest) = (intent.clone(), steamapps.to_owned(), manifest.to_owned());
    move || {
        let session = VerifiedSessionEnvironment::inspect(&intent, &steamapps, &manifest)?;
        VerifiedUserManager::inspect(&session, &intent)
    }
}

/// D2's restriction of the game's scope, asked of the same authenticated manager that observes launched units.
pub(crate) fn unit_cpus_host(
    intent: &ResearchIntentV1,
) -> anyhow::Result<super::diagnosis_confine::ConfineHost> {
    let port = super::diagnosis_confine::bus::DbusUnitCpus::new(
        ReauthenticatingBus::new(observation_authenticator(intent)),
        intent.uid,
    );
    Ok(super::diagnosis_confine::ConfineHost::new(
        Box::new(port),
        Path::new("/proc"),
        crate::telemetry::identity::read_boot_id()?,
        intent.uid,
        intent.app_id,
    ))
}

type UnitStateFn = Box<dyn FnMut(&str) -> anyhow::Result<UnitState> + Send>;
type UnitInvocationFn = Box<dyn FnMut(&str) -> anyhow::Result<Option<String>> + Send>;

/// The unit-state and invocation-id observations, both through one re-authenticating manager
/// connection so they always describe the same unit.
fn unit_witnesses(intent: &ResearchIntentV1) -> (UnitStateFn, UnitInvocationFn) {
    unit_witnesses_with(observation_authenticator(intent))
}

fn unit_witnesses_with(
    authenticate: impl FnMut() -> anyhow::Result<VerifiedUserManager> + Send + 'static,
) -> (UnitStateFn, UnitInvocationFn) {
    use std::sync::{Arc, Mutex};

    use super::launch_txn::UserManagerPort;
    let port = Arc::new(Mutex::new(DbusUserManagerPort::new(
        ReauthenticatingBus::new(authenticate),
    )));
    let state_port = Arc::clone(&port);
    (
        Box::new(move |unit| {
            state_port
                .lock()
                .map_err(|_| anyhow::anyhow!("user manager observer is poisoned"))?
                .unit_state(unit)
        }),
        Box::new(move |unit| {
            port.lock()
                .map_err(|_| anyhow::anyhow!("user manager observer is poisoned"))?
                .unit_invocation(unit)
        }),
    )
}

fn worker_tokens(socket: &Option<PathBuf>) -> anyhow::Result<usize> {
    let socket = socket
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("BlockedHostIdentity: no privileged worker socket"))?;
    UnixSocketPrivilegedActionService::new(socket.clone()).outstanding_tokens()
}

fn game_facts_factory(
    uid: u32,
    app_id: u32,
    build_id: u64,
    executable: PathBuf,
    settings_for: impl Fn(ProtonSource) -> (PathBuf, String) + Clone + Send + 'static,
) -> impl Fn() -> Box<dyn GameFacts + Send> + Send + 'static {
    move || {
        let settings_for = settings_for.clone();
        Box::new(ProcfsGameFacts::new(
            PathBuf::from("/proc"),
            uid,
            app_id,
            build_id,
            executable.clone(),
            Box::new(move |arm| {
                let (compat, relative) = settings_for(arm);
                let bytes =
                    super::confined_read::read_regular(&compat, &relative, 4 * 1024 * 1024)?;
                Ok(stutter_core::hash::sha256_hex(&bytes))
            }),
            Box::new(|| Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos())),
        ))
    }
}

/// The installed game and its absolute executable, taken from the registered library that actually
/// holds the manifest. Steam records `installdir` as a bare directory name below that library's
/// `steamapps/common`, so the executable is never derived from the primary library or the bare name.
fn verified_game(
    primary_steamapps: &Path,
    uid: u32,
) -> anyhow::Result<(CyberpunkInstallation, PathBuf)> {
    let libraries = discover_steam_libraries(primary_steamapps, uid)?;
    let (library, installation) = discover_cyberpunk_installation(&libraries, uid)?;
    let executable = library
        .join("common")
        .join(&installation.installation_directory)
        .join(GAME_EXECUTABLE);
    anyhow::ensure!(
        executable.is_absolute(),
        "the game executable is not an absolute path"
    );
    Ok((installation, executable))
}

/// The independent witnesses a restarted controller uses to retire an interrupted attempt. The
/// same real sources as the live host: the authenticated user manager (re-authenticated as
/// needed), procfs, and the worker's read-only token count.
pub fn build_recovery_witnesses(
    sources: &SessionHostSources,
    intent: &ResearchIntentV1,
) -> anyhow::Result<RecoveryWitnesses> {
    recovery_witnesses_for(sources, intent, false)
}

/// The witnesses for a campaign an earlier boot left in flight (Audit 30 section 1). What the old boot recorded is read from its
/// own records; whether anything it started still exists is asked only of the present host: the user manager of this boot and
/// the active graphical session (never the old session, which no longer exists), the study-prefix process domain, the game
/// observer and the worker. No Steam client has to be logged in, because nothing is launched and nothing is asked of Steam.
pub fn build_historical_witnesses(
    sources: &SessionHostSources,
    intent: &ResearchIntentV1,
) -> anyhow::Result<RecoveryWitnesses> {
    recovery_witnesses_for(sources, intent, true)
}

/// The user manager is always asked as it is now (`observation_authenticator`). `historical`: the process-tree check
/// compares nothing with the old boot's identities.
fn recovery_witnesses_for(
    sources: &SessionHostSources,
    intent: &ResearchIntentV1,
    historical: bool,
) -> anyhow::Result<RecoveryWitnesses> {
    use super::settlement::ProductionSettlementVerifier;
    let uid = crate::syscall::geteuid();
    let study_dir = sources.study_dir.clone();
    let (_, executable) = verified_game(&sources.steamapps, uid)?;
    let facts = game_facts_factory(
        uid,
        intent.app_id,
        intent.build_id,
        executable,
        move |arm| arm_settings(&study_dir, arm),
    );
    let mut tree_facts = facts();
    let (unit_state, unit_invocation) = unit_witnesses(intent);
    let (old_boot, export_path) = (
        intent.boot_id.clone(),
        super::evidence_archive::worker_export_path(sources.worker_socket.as_deref()),
    );
    // An earlier boot's restoration is read from the worker's own history of its transactions: a history that covers the campaign,
    // or an intent that never granted it mutation authority. A missing or partial export is unknown, never "nothing happened".
    let (issued, observation_only) = (intent.issued_unix_seconds, intent.actions.is_empty());
    let history = move || -> anyhow::Result<super::worker_provenance::WorkerHistoryProof> {
        let records = super::evidence_archive::export_records(&export_path)
            .map_err(|code| anyhow::anyhow!("{code}"))?;
        super::worker_provenance::historical_history(&records, &old_boot, issued, observation_only)
            .map_err(|code| anyhow::anyhow!("{code}"))
    };
    let worker_history: Option<super::recovery_gather::WorkerHistoryWitness> =
        historical.then(|| Box::new(history.clone()) as _);
    let (token_socket, restored_socket, claim_socket) = (
        sources.worker_socket.clone(),
        sources.worker_socket.clone(),
        sources.worker_socket.clone(),
    );
    Ok(RecoveryWitnesses {
        unit_state,
        unit_invocation,
        process_tree_settled: Box::new(move |dir, context| {
            if historical {
                super::lease_inspect::historical::historical_process_tree_settled(
                    dir,
                    context,
                    Path::new("/proc"),
                    &mut *tree_facts,
                )
            } else {
                owned_process_tree_settled(dir, context, Path::new("/proc"), &mut *tree_facts)
            }
        }),
        outstanding_worker_tokens: Box::new(move || worker_tokens(&token_socket)),
        transactions_restored: Box::new(move || {
            if worker_tokens(&restored_socket)? != 0 {
                return Ok(false);
            }
            if !historical {
                return Ok(true);
            }
            history().map(|_| true)
        }),
        worker_history,
        claim_verifier: Box::new(ProductionSettlementVerifier::new(
            PathBuf::from("/proc"),
            Some(Box::new(move || worker_tokens(&claim_socket))),
        )),
    })
}

/// Assemble the host for one frozen intent. The study prefix, Steam inventory and installation
/// are checked first; any missing source is an error and nothing is constructed.
pub fn build_session_host(
    sources: &SessionHostSources,
    intent: &ResearchIntentV1,
) -> anyhow::Result<Box<dyn AttemptHost + Send>> {
    let uid = crate::syscall::geteuid();
    let compat = compat_root(&sources.study_dir);
    verify_study_compatdata(&sources.steamapps, &sources.study_dir, &compat, uid, false)?;
    // The player's saves and cloud copy are fingerprinted before anything can launch. If that cannot be
    // done no host is built, so no launch ever runs over data that was never recorded; verification
    // compares the data afterwards with this baseline (G2: original data intact).
    super::host_hardware::record_baseline(
        &super::host_hardware::Roots::system(),
        &std::fs::File::open(&sources.study_dir)?,
        uid,
        &intent.digest()?,
    )?;
    super::protected_state::record_baseline(
        &sources.steamapps,
        &std::fs::File::open(&sources.study_dir)?,
        uid,
        &intent.digest()?,
    )?;
    // Every arm has its own private prefix directory, created empty if missing and verified like
    // the root, so no arm can inherit or disturb another arm's prefix, settings or results.
    for tool in &intent.tools {
        let arm_dir = arm_prefix_paths(&sources.study_dir, tool.source).0;
        prepare_arm_dir(&arm_dir)?;
        verify_study_compatdata(&sources.steamapps, &sources.study_dir, &arm_dir, uid, false)?;
    }
    let (observed_steam_client, installed_tool_path) =
        inventory_lookup(&sources.steamapps, &sources.proton_manifest, uid)?;
    let (mut installation, executable) = verified_game(&sources.steamapps, uid)?;
    // The inventory cannot prove entitlement; the signed-in account's own launch record is the
    // preflight evidence, and anything unreadable leaves it false so no host is built.
    installation.entitlement_verified = match (
        sources.steamapps.parent(),
        observed_steam_client
            .as_ref()
            .filter(|client| client.process.is_some()),
    ) {
        (Some(steam_root), Some(client)) => super::entitlement::authenticated_account_has_played(
            Path::new("/proc"),
            steam_root,
            client,
            intent.app_id,
        ),
        _ => false,
    };
    let tools = intent
        .tools
        .iter()
        .filter_map(|tool| installed_tool_path(tool).map(|path| (tool.source, path)))
        .collect();
    let settings_dir = sources.study_dir.clone();
    let facts = game_facts_factory(
        uid,
        intent.app_id,
        intent.build_id,
        executable,
        move |arm| arm_settings(&settings_dir, arm),
    );
    let results_dir = sources.study_dir.clone();
    let results_for: super::native_probe::ResultsFor =
        Box::new(move |arm| arm_prefix_paths(&results_dir, arm).1);

    let send_bus = ReauthenticatingBus::new(manager_authenticator(
        intent,
        &sources.steamapps,
        &sources.proton_manifest,
    ));
    let (unit_state, unit_invocation) = unit_witnesses(intent);
    let (steamapps, manifest) = (sources.steamapps.clone(), sources.proton_manifest.clone());
    let (token_socket, restored_socket) =
        (sources.worker_socket.clone(), sources.worker_socket.clone());
    build_production_host(
        intent,
        ProductionHostInputs {
            study_compat_data: compat,
            study_root: sources.study_dir.clone(),
            steamapps: sources.steamapps.clone(),
            proton_manifest: sources.proton_manifest.clone(),
            proc_root: PathBuf::from("/proc"),
            tools,
            installation,
            observed_steam_client,
            installed_tool_path,
            results_for,
            facts: Box::new(facts),
            manager: Box::new(DbusUserManagerPort::new(send_bus)),
            prepare: Box::new(move |slot, context| {
                prepare_from_host(&context.intent, slot, &steamapps, &manifest)
            }),
            unit_state,
            unit_invocation,
            outstanding_worker_tokens: Box::new(move || worker_tokens(&token_socket)),
            // Restoration is the worker reporting no issued-and-unrestored transaction.
            transactions_restored: Box::new(move || Ok(worker_tokens(&restored_socket)? == 0)),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(root: &Path) -> SessionHostSources {
        SessionHostSources {
            study_dir: root.join("study"),
            steamapps: root.join("steamapps"),
            proton_manifest: root.join("manifest.json"),
            worker_socket: None,
        }
    }

    /// A Steam layout with the game in a secondary library, as on a real multi-drive install.
    fn secondary_library_layout(root: &Path) -> PathBuf {
        let primary = root.join("primary");
        let secondary = root.join("secondary");
        std::fs::create_dir_all(primary.join("steamapps")).unwrap();
        let bin = secondary.join("steamapps/common/Cyberpunk 2077/bin/x64");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("Cyberpunk2077.exe"), b"MZfixture").unwrap();
        std::fs::write(
            secondary.join("steamapps/appmanifest_1091500.acf"),
            "\"AppState\" { \"appid\" \"1091500\" \"buildid\" \"42\" \"installdir\" \"Cyberpunk 2077\" \"StateFlags\" \"4\" \"TargetBuildID\" \"0\" \"BytesToDownload\" \"2\" \"BytesDownloaded\" \"2\" \"BytesToStage\" \"3\" \"BytesStaged\" \"3\" \"InstalledDepots\" { \"1\" { \"appid\" \"other\" } } }",
        )
        .unwrap();
        std::fs::write(
            primary.join("steamapps/libraryfolders.vdf"),
            format!(
                "\"libraryfolders\" {{ \"0\" {{ \"path\" \"{}\" }} \"1\" {{ \"path\" \"{}\" }} }}",
                primary.display(),
                secondary.display()
            ),
        )
        .unwrap();
        primary.join("steamapps")
    }

    #[test]
    fn the_executable_comes_from_the_library_that_holds_the_game_and_is_absolute() {
        let root = tempfile::tempdir().unwrap();
        let steamapps = secondary_library_layout(root.path());
        let uid = crate::syscall::geteuid();
        let (installation, executable) = verified_game(&steamapps, uid).unwrap();
        assert_eq!(installation.installation_directory, "Cyberpunk 2077");
        assert_eq!(
            executable,
            root.path()
                .join("secondary/steamapps/common/Cyberpunk 2077/bin/x64/Cyberpunk2077.exe")
        );
        // The real consumer accepts it: with no game running the observer reports absence rather
        // than failing on the path, which is what the former relative path caused.
        let facts = game_facts_factory(uid, 1_091_500, 42, executable, {
            let compat = root.path().to_owned();
            move |_| (compat.clone(), "s.json".to_owned())
        });
        assert!(facts().sight().is_ok());
        let relative = game_facts_factory(
            uid,
            1_091_500,
            42,
            PathBuf::from("Cyberpunk 2077").join(GAME_EXECUTABLE),
            {
                let compat = root.path().to_owned();
                move |_| (compat.clone(), "s.json".to_owned())
            },
        );
        assert!(relative().sight().is_err());
    }
    #[test]
    fn each_arm_has_its_own_prefix_results_and_settings_inside_the_study_directory() {
        let (compat, results, settings) = arm_prefix_paths(Path::new("/study"), ProtonSource::Ge);
        assert_eq!(compat, Path::new("/study/compatdata/ge"));
        assert!(results.starts_with("/study/compatdata/ge/pfx/drive_c/users/steamuser"));
        let other = arm_prefix_paths(Path::new("/study"), ProtonSource::CachyOs);
        assert_ne!(other.0, compat);
        assert_ne!(other.1, results);
        assert_ne!(other.2, settings);
        assert!(results.ends_with("benchmarkResults"));
        assert!(settings.ends_with("UserSettings.json"));
    }

    #[test]
    fn missing_sources_refuse_to_build_and_touch_nothing() {
        let root = tempfile::tempdir().unwrap();
        let intent = crate::autotune::research::tests::intent();
        let error = build_session_host(&sources(root.path()), &intent)
            .err()
            .expect("a host must not be built without its sources");
        assert!(!error.to_string().is_empty());
        // Nothing was created under the missing study directory.
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_worker_socket_is_an_error_never_zero_tokens() {
        assert!(worker_tokens(&None).is_err());
    }
}
