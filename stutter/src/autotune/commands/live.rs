use std::{path::PathBuf, sync::Arc, time::Duration};

use crate::{
    autotune::{
        planning::{dry_run, plan_io, profile_candidates, suggestion},
        profiles, runtime,
    },
    config::model::MonitorConfig,
    daemon::policy::{ActionSource, DaemonMode},
};

#[derive(Debug, Clone)]
pub struct AutotuneCommandInput {
    pub config: Option<PathBuf>,
    pub watch_process: Option<String>,
    pub tree_pid: Option<u32>,
    pub profiles: Option<PathBuf>,
    pub mode: DaemonMode,
    pub decision_log: Option<PathBuf>,
    pub duration_seconds: Option<u64>,
    pub washout_seconds: u64,
    pub washout_verify_interval_ms: u64,
    pub summary_ms: u64,
    pub preset: String,
    pub hwmon: bool,
    pub mangohud_log: Option<PathBuf>,
    pub auto_focus: bool,
    pub min_focus_confidence: f32,
    pub focus_source: crate::config::FocusSource,
    pub foreground_window: bool,
    pub foreground_source: crate::config::ForegroundSource,
    pub foreground_poll_ms: u64,
    pub foreground_max_stale_ms: u64,
    pub allow_system_wide_suggestions: bool,
    pub allow_medium_risk: bool,
    pub high_risk_dry_run: bool,
    pub dry_run_all_safe: bool,
}

fn ensure_supported_live_autotune_mode(
    mode: DaemonMode,
    allow_medium_risk: bool,
    dry_run_all_safe: bool,
) -> anyhow::Result<()> {
    if dry_run_all_safe && mode != DaemonMode::Suggest {
        anyhow::bail!("--dry-run-all-safe requires --mode suggest");
    }

    match mode {
        DaemonMode::Observe | DaemonMode::Suggest | DaemonMode::ApplyLowRisk => Ok(()),
        DaemonMode::ApplyMediumRisk if allow_medium_risk => Ok(()),
        DaemonMode::ApplyMediumRisk => {
            anyhow::bail!(
                "apply-medium-risk requires --allow-medium-risk and only applies reversible process-local candidates"
            )
        }
        DaemonMode::ApplyHighRisk => anyhow::bail!(
            "apply-high-risk is reserved internally and is not exposed by live autotune"
        ),
    }
}

fn validate_live_target_selection(
    input: &AutotuneCommandInput,
    bounded_service: bool,
) -> anyhow::Result<()> {
    let mode = input.mode;
    if !mode.supports_apply() {
        return Ok(());
    }
    let qualified_auto = bounded_service
        && mode == DaemonMode::ApplyMediumRisk
        && input.auto_focus
        && input.focus_source == crate::config::FocusSource::Heuristic
        && !input.foreground_window;
    if input.auto_focus && !qualified_auto {
        anyhow::bail!(
            "{mode} does not support --auto-focus yet; pass --tree-pid or --watch-process"
        );
    }
    if input.tree_pid.is_none() && input.watch_process.is_none() && !qualified_auto {
        anyhow::bail!("{mode} requires --tree-pid or --watch-process");
    }
    Ok(())
}

fn runtime_config_for_command(
    input: &AutotuneCommandInput,
    mode: DaemonMode,
    profiles: Vec<crate::profiles::Profile>,
    game_cgroup: Option<PathBuf>,
) -> anyhow::Result<runtime::AutotuneRuntimeConfig> {
    let mut daemon_config = runtime::daemon_config_for_runtime_mode(
        mode,
        ActionSource::AutotuneRuntime,
        input.tree_pid,
        input.watch_process.clone(),
    );

    // The user's config file configures the daemon policy (cgroup targets, worker socket, workload
    // policy); flags given on the command line still win over it.
    let user_config = match input.config.as_deref() {
        Some(path) => Some(crate::config_file::load_user_config_at(path)?),
        None => crate::config_file::load_user_config()?,
    };
    crate::config_file::apply_daemon_user_config_overrides(
        &mut daemon_config,
        user_config.as_ref(),
    );
    if game_cgroup.is_some() {
        daemon_config.safety.cgroup_targets.game_cgroup = game_cgroup;
    }
    daemon_config.safety.min_confidence = input.min_focus_confidence;
    daemon_config.autotune.washout_seconds = input.washout_seconds;
    daemon_config.safety.allow_system_wide_suggestions = input.allow_system_wide_suggestions;
    daemon_config.autotune.allow_medium_risk_apply = input.allow_medium_risk;
    daemon_config.autotune.high_risk_dry_run =
        mode == DaemonMode::Suggest && input.high_risk_dry_run;

    if matches!(mode, DaemonMode::ApplyLowRisk | DaemonMode::ApplyMediumRisk) {
        daemon_config.autotune.candidate_window_seconds = input.duration_seconds.unwrap_or(30);
    }

    // Installed service components select the worker boundary explicitly. Configuration cannot
    // turn the service into an in-process mutator or spawn an unprivileged replacement worker.
    if let Some(socket) = std::env::var_os("STUTTER_SERVICE_WORKER_SOCKET") {
        daemon_config.autotune.worker_only_mutation = true;
        daemon_config.autotune.manage_privileged_worker = false;
        daemon_config.autotune.unsafe_in_process_privileged_worker = false;
        daemon_config.autotune.privileged_worker_socket = Some(socket.into());
    }
    let config = runtime::AutotuneRuntimeConfig::from_daemon_config(
        daemon_config,
        input.decision_log.clone(),
    )
    .with_profiles(profiles)
    .with_dry_run_all_safe(input.dry_run_all_safe)
    .with_washout(input.washout_seconds, input.washout_verify_interval_ms);

    Ok(config)
}

pub async fn autotune_command(input: AutotuneCommandInput) -> anyhow::Result<()> {
    autotune_command_with(input, None).await
}

/// What an in-process validation campaign adds to the live controller: the exact-scope override
/// and state paths isolated from the user's real autotune state. The CLI and the remote agent
/// never construct one, so the override cannot be requested by a flag or by a remote caller.
#[derive(Clone, Debug)]
pub struct ValidationRun {
    pub grant: crate::autotune::autonomous_support::ValidationOverride,
    pub history_log: PathBuf,
    pub controller_journal_path: PathBuf,
    /// How long the monitor session runs. The candidate window is `duration_seconds`; a whole
    /// experiment (baseline, washout, candidate window) needs a longer session.
    pub session_seconds: u64,
    /// Medium-risk mutation goes through the production privileged-service path; a campaign
    /// whose disposable target the controller's own user owns runs that service in-process.
    pub in_process_privileged: bool,
    /// Only background processes descending from this one are offender candidates.
    pub offender_scope_parent: Option<u32>,
    /// The administrator-configured game cgroup (relative to the cgroup root) the cgroup
    /// provider may place the game into during this run.
    pub game_cgroup: Option<PathBuf>,
}

/// Blocking form for harnesses that own no async runtime.
pub fn autotune_command_blocking(
    input: AutotuneCommandInput,
    validation: Option<ValidationRun>,
) -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(autotune_command_with(input, validation))
}

/// The live controller with optional validation-campaign settings.
pub async fn autotune_command_with(
    mut input: AutotuneCommandInput,
    validation: Option<ValidationRun>,
) -> anyhow::Result<()> {
    if input.profiles.is_none() {
        let config = match input.config.as_deref() {
            Some(path) => Some(crate::config_file::load_user_config_at(path)?),
            None => crate::config_file::load_user_config()?,
        };
        input.profiles = config
            .and_then(|config| config.autotune)
            .and_then(|config| config.profiles);
    }
    let mode = input.mode;
    ensure_supported_live_autotune_mode(mode, input.allow_medium_risk, input.dry_run_all_safe)?;

    validate_live_target_selection(
        &input,
        std::env::var_os("STUTTER_SERVICE_WORKER_SOCKET").is_some(),
    )?;

    if mode == DaemonMode::Suggest
        && let (Some(profiles_path), Some(tree_pid)) = (input.profiles.as_deref(), input.tree_pid)
    {
        let loaded_profiles = profiles::load_autotune_profiles(profiles_path)?;
        let candidates = profile_candidates::generate_profile_candidates(
            &loaded_profiles.profiles,
            tree_pid,
            None,
        );
        let dry_run_records = dry_run::dry_run_candidates(&candidates);
        let plan_dir = plan_io::default_candidate_plan_dir();
        let suggestions = suggestion::suggestions_from_candidates_and_dry_run_records(
            &candidates,
            &dry_run_records,
            &plan_dir,
            Some(profiles_path),
            crate::actions::SafetyClass::ReversibleMediumRisk,
            "scheduler pressure detected on Game/WineServer classes",
        )?;
        suggestion::print_candidate_suggestions(&suggestions);
    }

    let loaded_profiles = match input.profiles.as_deref() {
        Some(path) => Some(profiles::load_autotune_profiles(path)?),
        None => None,
    };

    if let Some(loaded_profiles) = &loaded_profiles {
        println!(
            "autotune profiles={} count={} candidates={}",
            loaded_profiles.path.display(),
            loaded_profiles.len(),
            loaded_profiles.profile_names().join(",")
        );
    }

    let session_seconds = validation.as_ref().map(|run| run.session_seconds);

    let profile_list = loaded_profiles
        .as_ref()
        .map(|loaded| loaded.profiles.clone())
        .unwrap_or_default();

    let mut runtime_config = runtime_config_for_command(
        &input,
        mode,
        profile_list,
        validation.as_ref().and_then(|run| run.game_cgroup.clone()),
    )?;
    // A live session persists its journal, ledger and candidate memory beside each other.
    if runtime_config.controller_journal_path.is_none() {
        runtime_config.controller_journal_path =
            Some(crate::autotune::controller_journal::default_controller_journal_path());
    }
    if let Some(run) = validation {
        if run.grant.operation == crate::autotune::operation::MutationOperationKind::Nice {
            // The controller restores demoted tasks on shutdown; see `raise_nice_rlimit_for_validation`.
            crate::syscall::raise_nice_rlimit_for_validation()?;
        }
        runtime_config.validation_override = Some(run.grant);
        runtime_config.offender_scope_parent = run.offender_scope_parent;
        runtime_config.history_log = Some(run.history_log);
        runtime_config.controller_journal_path = Some(run.controller_journal_path);
        runtime_config
            .daemon_config
            .autotune
            .unsafe_in_process_privileged_worker = run.in_process_privileged;
    }

    runtime::validate_runtime_config(&runtime_config)?;
    let research = runtime_config
        .daemon_config
        .autotune
        .research_socket_dir
        .is_some();
    let monitor_config = session_monitor_config(&input, mode, session_seconds, research)?;
    if matches!(mode, DaemonMode::ApplyLowRisk | DaemonMode::ApplyMediumRisk) {
        // Restore what a crashed controller left applied before planning anything new.
        crate::autotune::startup_recovery::recover_before_start(
            crate::autotune::startup_recovery::startup_recovery_config_for_runtime(&runtime_config),
        )?;
    }

    let duration = if matches!(mode, DaemonMode::ApplyLowRisk | DaemonMode::ApplyMediumRisk) {
        None
    } else {
        input.duration_seconds.map(Duration::from_secs)
    };
    let exit =
        runtime::run_autotune_controller_session(monitor_config, runtime_config, None, duration)
            .await?;

    if let Some(last_decision) = exit.last_decision {
        println!(
            "autotune runtime finished reason=\"{}\" last_decision={} diagnostic_raw_score_total={}",
            exit.reason, last_decision.decision, last_decision.diagnostic_raw_score_total
        );
    } else {
        println!("autotune runtime finished reason=\"{}\"", exit.reason);
    }

    Ok(())
}

/// The session's monitor configuration. The resident research observer records a window only with
/// GPU and CPU-frequency samples behind it, so research turns both on whatever the preset says.
fn session_monitor_config(
    input: &AutotuneCommandInput,
    mode: DaemonMode,
    validation_session_seconds: Option<u64>,
    research: bool,
) -> anyhow::Result<Arc<MonitorConfig>> {
    // In an apply mode `--duration-seconds` is the candidate window, not the length of the
    // session: the session runs until its workload exits or it is stopped.
    let duration_seconds = match validation_session_seconds {
        Some(seconds) => Some(seconds),
        None => input.duration_seconds.filter(|_| !mode.supports_apply()),
    };
    let mut config = crate::cli::autotune_monitor_config(&AutotuneCommandInput {
        duration_seconds,
        ..input.clone()
    })?;
    if research {
        let probes = &mut Arc::make_mut(&mut config).probes;
        probes.hwmon = true;
        probes.cpu_freq = true;
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autotune_child_modules_are_not_public_submodules() {
        let source = include_str!("../mod.rs");

        let public_child_modules: Vec<&str> = source
            .lines()
            .map(str::trim_start)
            .filter(|line| line.starts_with("pub mod "))
            .collect();

        assert!(
            public_child_modules.is_empty(),
            "autotune child modules must stay crate-private and be exposed intentionally through api::autotune: {public_child_modules:?}"
        );
    }

    #[test]
    fn autotune_root_module_is_thin_facade() {
        let source = include_str!("../mod.rs");

        assert!(
            !source.contains("pub struct AutotuneCommandInput"),
            "AutotuneCommandInput must live in autotune::commands::live, not autotune/mod.rs"
        );
        assert!(
            !source.contains("pub async fn autotune_command"),
            "autotune_command must live in autotune::commands::live, not autotune/mod.rs"
        );
        assert!(
            !source.contains("fn runtime_config_for_command"),
            "runtime_config_for_command must live in autotune::commands::live, not autotune/mod.rs"
        );
        assert!(
            !source.contains("println!("),
            "autotune/mod.rs must not contain command rendering or printing"
        );
    }

    #[test]
    fn the_users_config_file_configures_the_live_session_s_daemon_policy() {
        let dir = std::env::temp_dir().join(format!(
            "stutter-live-config-{}-{}",
            std::process::id(),
            crate::audit::unix_nanos_now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "daemon_game_cgroup = \"/soak/target\"\ndaemon_denied_action_families = [\"cpu_affinity_profile\"]\n\n[autotune]\nmanage_privileged_worker = false\nprivileged_worker_socket = \"/run/stutter/worker.sock\"\n",
        )
        .unwrap();
        let mut input = base_autotune_input(DaemonMode::ApplyMediumRisk);
        input.config = Some(path);
        input.allow_medium_risk = true;

        let config =
            runtime_config_for_command(&input, DaemonMode::ApplyMediumRisk, Vec::new(), None)
                .unwrap();

        let daemon = &config.daemon_config;
        assert_eq!(
            daemon.safety.cgroup_targets.game_cgroup,
            Some(PathBuf::from("/soak/target"))
        );
        assert!(
            daemon
                .safety
                .denied_action_families
                .contains("cpu_affinity_profile")
        );
        assert!(!daemon.autotune.manage_privileged_worker);
        assert_eq!(
            daemon.autotune.privileged_worker_socket,
            Some(PathBuf::from("/run/stutter/worker.sock"))
        );
        assert!(
            daemon.autotune.allow_medium_risk_apply,
            "the flag still unlocks it"
        );
    }

    fn base_autotune_input(mode: DaemonMode) -> AutotuneCommandInput {
        AutotuneCommandInput {
            config: None,
            watch_process: None,
            tree_pid: Some(1234),
            profiles: None,
            mode,
            decision_log: None,
            duration_seconds: Some(1),
            washout_seconds: crate::autotune::washout::DEFAULT_WASHOUT_SECONDS,
            washout_verify_interval_ms:
                crate::autotune::washout::DEFAULT_WASHOUT_VERIFY_INTERVAL_MS,
            summary_ms: 1000,
            preset: "diagnosis".to_owned(),
            hwmon: false,
            mangohud_log: None,
            auto_focus: false,
            min_focus_confidence: crate::autotune::DEFAULT_MIN_FOCUS_CONFIDENCE,
            focus_source: crate::config::FocusSource::Hybrid,
            foreground_window: false,
            foreground_source: crate::config::ForegroundSource::Auto,
            foreground_poll_ms: 1000,
            foreground_max_stale_ms: 2500,
            allow_system_wide_suggestions: false,
            allow_medium_risk: false,
            high_risk_dry_run: false,
            dry_run_all_safe: false,
        }
    }

    #[test]
    fn runtime_config_builder_accepts_all_controller_modes() {
        for mode in [
            DaemonMode::Observe,
            DaemonMode::Suggest,
            DaemonMode::ApplyLowRisk,
        ] {
            let input = base_autotune_input(mode);
            ensure_supported_live_autotune_mode(
                mode,
                input.allow_medium_risk,
                input.dry_run_all_safe,
            )
            .unwrap();
            runtime_config_for_command(&input, mode, Vec::new(), None).unwrap();
        }
    }

    #[test]
    fn verify_autotune_construction_applies_mode_and_target_to_daemon_config() {
        let mut input = base_autotune_input(DaemonMode::ApplyLowRisk);
        input.tree_pid = Some(4444);
        input.watch_process = Some("Game.exe".to_owned());
        input.min_focus_confidence = 0.88;

        let config =
            runtime_config_for_command(&input, DaemonMode::ApplyLowRisk, Vec::new(), None).unwrap();

        assert_eq!(config.daemon_config.mode, DaemonMode::ApplyLowRisk);
        assert_eq!(config.daemon_config.target.tree_pids, vec![4444]);
        assert_eq!(
            config.daemon_config.target.watch_process.as_deref(),
            Some("Game.exe")
        );
        assert_eq!(config.daemon_config.safety.min_confidence, 0.88);
        assert_eq!(config.daemon_policy.mode, DaemonMode::ApplyLowRisk);
        assert_eq!(config.daemon_policy.min_confidence, 0.88);
    }

    #[test]
    fn medium_live_mode_requires_unlock_and_high_live_mode_is_reserved() {
        let err = ensure_supported_live_autotune_mode(DaemonMode::ApplyMediumRisk, false, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("requires --allow-medium-risk"));

        ensure_supported_live_autotune_mode(DaemonMode::ApplyMediumRisk, true, false)
            .expect("medium-risk live mode should be allowed with explicit unlock");

        let err = ensure_supported_live_autotune_mode(DaemonMode::ApplyHighRisk, true, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("reserved internally"));
        assert!(!err.contains("not implemented"));
    }

    #[test]
    fn dry_run_all_safe_requires_suggest_mode() {
        let err = ensure_supported_live_autotune_mode(DaemonMode::ApplyLowRisk, false, true)
            .unwrap_err()
            .to_string();

        assert!(err.contains("--dry-run-all-safe requires --mode suggest"));
    }

    #[tokio::test]
    async fn apply_low_risk_requires_target() {
        let input = AutotuneCommandInput {
            config: None,
            watch_process: None,
            tree_pid: None,
            profiles: None,
            mode: DaemonMode::ApplyLowRisk,
            decision_log: None,
            duration_seconds: Some(1),
            washout_seconds: crate::autotune::washout::DEFAULT_WASHOUT_SECONDS,
            washout_verify_interval_ms:
                crate::autotune::washout::DEFAULT_WASHOUT_VERIFY_INTERVAL_MS,
            summary_ms: 1000,
            preset: "diagnosis".to_owned(),
            hwmon: false,
            mangohud_log: None,
            auto_focus: false,
            min_focus_confidence: crate::autotune::DEFAULT_MIN_FOCUS_CONFIDENCE,
            focus_source: crate::config::FocusSource::Hybrid,
            foreground_window: false,
            foreground_source: crate::config::ForegroundSource::Auto,
            foreground_poll_ms: 1000,
            foreground_max_stale_ms: 2500,
            allow_system_wide_suggestions: false,
            allow_medium_risk: false,
            high_risk_dry_run: false,
            dry_run_all_safe: false,
        };

        let err = autotune_command(input).await.unwrap_err().to_string();
        assert_eq!(err, "apply-low-risk requires --tree-pid or --watch-process");
    }

    #[tokio::test]
    async fn apply_low_risk_rejects_auto_focus_selector() {
        let input = AutotuneCommandInput {
            config: None,
            watch_process: None,
            tree_pid: None,
            profiles: None,
            mode: DaemonMode::ApplyLowRisk,
            decision_log: None,
            duration_seconds: Some(1),
            washout_seconds: crate::autotune::washout::DEFAULT_WASHOUT_SECONDS,
            washout_verify_interval_ms:
                crate::autotune::washout::DEFAULT_WASHOUT_VERIFY_INTERVAL_MS,
            summary_ms: 1000,
            preset: "diagnosis".to_owned(),
            hwmon: false,
            mangohud_log: None,
            auto_focus: true,
            min_focus_confidence: crate::autotune::DEFAULT_MIN_FOCUS_CONFIDENCE,
            focus_source: crate::config::FocusSource::Hybrid,
            foreground_window: false,
            foreground_source: crate::config::ForegroundSource::Auto,
            foreground_poll_ms: 1000,
            foreground_max_stale_ms: 2500,
            allow_system_wide_suggestions: false,
            allow_medium_risk: false,
            high_risk_dry_run: false,
            dry_run_all_safe: false,
        };

        let err = autotune_command(input).await.unwrap_err().to_string();
        assert_eq!(
            err,
            "apply-low-risk does not support --auto-focus yet; pass --tree-pid or --watch-process"
        );
    }
    #[test]
    fn only_the_bounded_heuristic_worker_service_accepts_autonomous_discovery() {
        let mut input = base_autotune_input(DaemonMode::ApplyMediumRisk);
        input.tree_pid = None;
        input.auto_focus = true;
        input.focus_source = crate::config::FocusSource::Heuristic;
        assert!(validate_live_target_selection(&input, true).is_ok());
        assert!(validate_live_target_selection(&input, false).is_err());
        input.focus_source = crate::config::FocusSource::Hybrid;
        assert!(validate_live_target_selection(&input, true).is_err());
        input.focus_source = crate::config::FocusSource::Heuristic;
        input.mode = DaemonMode::ApplyLowRisk;
        assert!(validate_live_target_selection(&input, true).is_err());
    }

    #[test]
    fn research_samples_the_gpu_and_cpu_frequency_under_the_lightweight_preset() {
        let input = AutotuneCommandInput {
            preset: "lightweight".to_owned(),
            auto_focus: true,
            focus_source: crate::config::FocusSource::Heuristic,
            ..base_autotune_input(DaemonMode::ApplyMediumRisk)
        };
        for (research, sampled) in [(false, false), (true, true)] {
            let config =
                session_monitor_config(&input, DaemonMode::ApplyMediumRisk, None, research)
                    .unwrap();

            assert_eq!(config.probes.hwmon, sampled, "research={research}");
            assert_eq!(config.probes.cpu_freq, sampled, "research={research}");
        }
    }
}
