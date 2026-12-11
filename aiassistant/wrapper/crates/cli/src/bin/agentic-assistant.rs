//! `agentic-assistant` CLI binary entrypoint.

#[tokio::main]
async fn main() {
    match aa_cli::run_cli().await {
        Ok(code) => {
            if code != 0 {
                std::process::exit(code);
            }
        }
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    }
}
