//! Binary entrypoint for the Agentic Assistant server (`aa-server`).

use std::process::ExitCode;

use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = aa_daemon::cli::Cli::parse();
    match aa_daemon::run_cli(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("aa-server error: {err}");
            ExitCode::FAILURE
        }
    }
}
