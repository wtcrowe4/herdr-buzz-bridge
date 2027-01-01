//! Subcommands.

pub mod board;
pub mod daemon;
pub mod doctor;
pub mod hook;
pub mod init;

use anyhow::Result;

use crate::config::{Config, SourceKind};
use crate::herdr::{cli::CliSource, parse::Scope, socket::SocketSource, AnySource};

/// Build the configured herdr source.
pub fn herdr_source(cfg: &Config) -> Result<AnySource> {
    let scope = Scope {
        workspaces: cfg.herdr.workspaces.clone(),
        include_titles: cfg.buzz.include_titles,
    };
    Ok(match cfg.herdr.source {
        SourceKind::Socket => AnySource::Socket(SocketSource::new(cfg.socket_path()?, scope)),
        SourceKind::Cli => AnySource::Cli(CliSource {
            bin: cfg.herdr.bin.clone(),
            scope,
        }),
    })
}
