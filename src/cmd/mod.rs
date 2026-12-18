//! Subcommands.

pub mod board;
pub mod daemon;
pub mod doctor;
pub mod init;

use anyhow::Result;

use crate::config::{Config, SourceKind};
use crate::herdr::{cli::CliSource, socket::SocketSource, AnySource};

/// Build the configured herdr source.
pub fn herdr_source(cfg: &Config) -> Result<AnySource> {
    Ok(match cfg.herdr.source {
        SourceKind::Socket => AnySource::Socket(SocketSource::new(
            cfg.socket_path()?,
            cfg.herdr.workspaces.clone(),
        )),
        SourceKind::Cli => AnySource::Cli(CliSource {
            bin: cfg.herdr.bin.clone(),
            workspaces: cfg.herdr.workspaces.clone(),
        }),
    })
}
