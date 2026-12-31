pub mod api;
pub(crate) mod api_integration;
#[cfg(test)]
mod parser_robustness_tests;
pub(crate) mod state_home;
pub(crate) mod syscall;

pub(crate) mod actions;
pub(crate) mod agent;
pub(crate) mod alert;
pub(crate) mod artifacts;
pub(crate) mod atomic_file;
pub(crate) mod autotune;
pub(crate) mod boot_campaign;
pub(crate) mod boot_environment;
pub(crate) mod bounded_file;
pub(crate) mod config;
pub(crate) mod daemon;
pub(crate) mod daemon_policy;
pub(crate) mod error;
pub(crate) mod events;
pub(crate) mod focus;
pub(crate) mod game_run;
pub(crate) mod interrupt;
pub(crate) mod ndjson_tail;
pub(crate) mod presets;
pub(crate) mod probe_activation;
pub(crate) mod probe_registry;
pub(crate) mod process;
pub(crate) mod process_tree;
pub(crate) mod procfs;
pub(crate) mod session;
pub(crate) mod session_events;
pub(crate) mod session_io;

pub(crate) mod advisor;
pub(crate) mod affinity;
pub(crate) mod ascii_match;
pub(crate) mod audit;
pub(crate) mod capability_tiers;
pub(crate) mod cli;
pub(crate) mod commands;
pub(crate) mod community_rules;
pub(crate) mod config_file;
pub(crate) mod diagnosis;
pub(crate) mod display_path_compare;
pub(crate) mod display_topology;
pub(crate) mod dmabuf_log;
pub(crate) mod doctor;
pub(crate) mod drm_fence_tracepoints;
pub(crate) mod drm_tracepoints;
pub(crate) mod ebpf;
pub(crate) mod ebpf_loader;
pub(crate) mod flamegraph;
pub(crate) mod foreground;
pub(crate) mod gpu_engine;
pub(crate) mod hwmon;
pub(crate) mod integrations;
pub(crate) mod irq_attribution;
pub(crate) mod irq_inspect;
pub(crate) mod mangohud;
pub(crate) mod metadata;
pub(crate) mod metrics;
mod nearest_rank;
pub(crate) mod otel;
pub(crate) mod perf_counters;
pub(crate) mod probe_catalog;
pub(crate) mod profile_restore;
pub(crate) mod profiles;
pub(crate) mod prometheus;
pub(crate) mod prove_fix;
pub(crate) mod psi;
pub(crate) mod recommend;
pub(crate) mod recorder;
pub(crate) mod release;
pub(crate) mod remote;
pub(crate) mod report;
pub(crate) mod runtime_slices;
pub(crate) mod scenario;
pub(crate) mod sched_state;
pub(crate) mod scorer;
pub(crate) mod scx;
pub(crate) mod service;
pub(crate) mod spike;
pub(crate) mod summary;
pub(crate) mod system_inventory;
pub(crate) mod tasks;
pub(crate) mod telemetry;
pub(crate) mod topology;
pub(crate) mod topology_hwloc;
pub(crate) mod topology_v2;
pub(crate) mod tui;
pub(crate) mod tune;
pub(crate) mod validate;
pub(crate) mod watch;
pub(crate) mod wayland_presentation;
pub(crate) mod wayland_probe;

pub use api::error::StutterError;

pub async fn run_cli() -> Result<(), StutterError> {
    run_parsed_cli(cli::parse_app_command()).await
}

#[cfg(test)]
async fn run_cli_from<I, T>(args: I) -> Result<(), StutterError>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    run_parsed_cli(cli::parse_app_command_from(args)).await
}

/// Print a failed command's error for a person and give its exit status: 2 for a usage error,
/// as the argument parser's own convention has it, 1 for anything that failed while running.
pub fn report_cli_error(error: &StutterError) -> u8 {
    match error {
        StutterError::Command(error) => {
            if let Some(usage) = error.downcast_ref::<clap::Error>() {
                // A closed stderr leaves nowhere to report to; the status still says it.
                let _ = usage.print();
                return 2;
            }
            eprintln!("Error: {error:#}");
        }
        other => eprintln!("Error: {other}"),
    }
    1
}

async fn run_parsed_cli(command: anyhow::Result<commands::AppCommand>) -> Result<(), StutterError> {
    let command = match command {
        Ok(command) => command,
        Err(err) if cli::is_successful_clap_display_error(&err) => {
            cli::print_clap_display_error(err)?;
            return Ok(());
        }
        Err(err) => return Err(StutterError::Command(as_usage_error(err))),
    };

    commands::dispatch(command).await
}

/// Arguments refused while they were being read are a usage error, whichever check refused them. A file that
/// could not be read is a failure of the command.
fn as_usage_error(error: anyhow::Error) -> anyhow::Error {
    if error.is::<clap::Error>() || error.chain().any(|cause| cause.is::<std::io::Error>()) {
        return error;
    }
    clap::Error::raw(
        clap::error::ErrorKind::ValueValidation,
        format!("{error:#}\n"),
    )
    .into()
}

#[cfg(test)]
mod cli_runner_tests {
    use super::*;

    #[tokio::test]
    async fn clap_help_requests_are_successful_cli_exits() {
        let cases = [
            ["stutter", "--help"].as_slice(),
            ["stutter", "daemon", "--help"].as_slice(),
            ["stutter", "daemon", "status", "--help"].as_slice(),
            ["stutter", "rules", "check", "--help"].as_slice(),
            ["stutter", "profile-template", "--help"].as_slice(),
        ];

        for args in cases {
            run_cli_from(args).await.unwrap_or_else(|err| {
                panic!("help request was converted into an error: {args:?}: {err}")
            });
        }
    }

    #[tokio::test]
    async fn real_parse_errors_still_use_command_error_path() {
        let err = run_cli_from(["stutter", "rules", "check"])
            .await
            .expect_err("missing required args should remain an error");

        assert!(matches!(err, StutterError::Command(_)));
    }
}

#[cfg(test)]
mod architecture_tests;
#[cfg(test)]
mod artifact_contract_tests;
#[cfg(test)]
mod recording_fixture_tests;
#[cfg(test)]
mod regression_tests;
#[cfg(test)]
mod runnable_depth_tests;
#[cfg(test)]
mod test_fixture_builder;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod validation_corpus_tests;
pub(crate) mod workload_progress;

#[cfg(test)]
mod cli_exit_tests {
    use super::*;

    #[tokio::test]
    async fn a_usage_error_exits_two_and_a_failed_command_one() {
        let usage = run_cli_from(["stutter", "research", "execute"])
            .await
            .unwrap_err();
        assert_eq!(report_cli_error(&usage), 2);
        let refused = run_cli_from(["stutter", "agent", "--max-targets", "0"])
            .await
            .unwrap_err();
        assert!(refused.to_string().contains("--max-targets"), "{refused}");
        assert_eq!(report_cli_error(&refused), 2);
        let failed = StutterError::Command(anyhow::anyhow!("it failed"));
        assert_eq!(report_cli_error(&failed), 1);
    }
}
