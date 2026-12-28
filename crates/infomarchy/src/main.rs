//! `infomarchy` — one binary: the daemon (desk + overlay + collector + IPC
//! server) and the CLI client for every IPC verb.

mod cli;
mod daemon;

use clap::Parser;

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("INFOMARCHY_LOG").unwrap_or_else(|_| "warn".into()))
        .with_writer(std::io::stderr)
        .init();
    let args = cli::Cli::parse();
    match args.command.unwrap_or(cli::Command::Daemon(cli::DaemonArgs::default())) {
        cli::Command::Daemon(d) => daemon::run(d),
        cli::Command::Snapshot { json: _, demo, direct } if direct || demo => cli::snapshot_direct(demo),
        other => cli::client(other),
    }
}
