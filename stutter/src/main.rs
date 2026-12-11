#[tokio::main]
async fn main() -> std::process::ExitCode {
    env_logger::init();

    match stutter::run_cli().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => std::process::ExitCode::from(stutter::report_cli_error(&error)),
    }
}
