//! herdr-buzz: "Herdr Bot" for Buzz. Posts herdr agent state to a channel.

// Tests may unwrap freely.
#![cfg_attr(test, allow(clippy::unwrap_used))]

mod buzz;
mod cmd;
mod config;
mod core;
mod herdr;
mod spool;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "herdr-buzz", version, about)]
struct Cli {
    /// Config file. Default: $XDG_CONFIG_HOME/herdr-buzz/config.toml
    #[arg(long, global = true, env = "HERDR_BUZZ_CONFIG")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Watch herdr and post state transitions to the Buzz channel.
    Daemon {
        /// Print messages instead of posting them (no relay connection).
        #[arg(long)]
        dry_run: bool,
        /// Obey owner @mentions (prompt allowlisted agents). Also needs
        /// `[inbound] enabled = true` in the config. Off by default.
        #[arg(long)]
        enable_inbound: bool,
    },
    /// Check config, key permissions, herdr and relay connectivity, membership.
    Doctor {
        /// Skip relay checks.
        #[arg(long)]
        offline: bool,
    },
    /// Print the current agent board as markdown.
    Board,
    /// Create the config dir, a config file and a bot key (never overwrites).
    Init,
    /// Claude Code hook handler (Notification, Stop): reads hook JSON on stdin
    /// and records why this pane's agent is blocked / what it said last.
    /// Local only, prints nothing, always exits 0.
    Hook {
        /// Ignored. Accepted so a typo in a hook command can never make this
        /// exit with an error (exit 2 from a Stop hook keeps Claude working).
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
        _ignored: Vec<String>,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    // The hook path must never fail or print, whatever its argv: handle it
    // before clap, config or TLS setup.
    if std::env::args().nth(1).as_deref() == Some("hook") {
        cmd::hook::run();
        return Ok(());
    }
    let cli = Cli::parse();
    // wss:// needs a process-wide rustls provider; nothing else selects one.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let config_path = match cli.config {
        Some(p) => p,
        None => config::default_config_path()?,
    };
    match cli.command {
        Command::Daemon {
            dry_run,
            enable_inbound,
        } => cmd::daemon::run(&config_path, dry_run, enable_inbound).await,
        Command::Doctor { offline } => cmd::doctor::run(&config_path, offline).await,
        Command::Board => cmd::board::run(&config_path).await,
        Command::Init => cmd::init::run(&config_path),
        Command::Hook { .. } => {
            cmd::hook::run();
            Ok(())
        }
    }
}
