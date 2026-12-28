use clap::Parser;
use nmouse::config::Config;
use std::{io, process::ExitCode, time::Duration};
use tosub::Subsystem;
use tracing_subscriber::EnvFilter;

/// Without what worterbuch considers an error when there is no data yet.
const DEFAULT_LOG: &str =
    "warn,nmouse=info,worterbuch::persistence::json=off,worterbuch::server::common=off";

#[tokio::main]
async fn main() -> miette::Result<ExitCode> {
    let config = Config::parse();
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(DEFAULT_LOG)),
        )
        .init();

    tosub::build_root("nmouse")
        .catch_signals()
        .with_timeout(Duration::from_secs(5))
        .start(async move |subsys: Subsystem| {
            nmouse::start(&subsys, config).await?;
            subsys.shutdown_requested().await;
            Ok::<(), miette::Report>(())
        })
        .await
}
