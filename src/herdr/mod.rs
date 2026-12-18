//! herdr adapter: where agent state comes from.

pub mod cli;
pub mod parse;
pub mod prompt;
pub mod socket;

use std::future::Future;

use anyhow::Result;

use crate::core::model::PaneSnapshot;

/// Anything that can produce the current set of panes.
pub trait HerdrSource {
    fn snapshot(&self) -> impl Future<Output = Result<Vec<PaneSnapshot>>> + Send;
}

/// Socket or CLI, picked from config at runtime.
pub enum AnySource {
    Socket(socket::SocketSource),
    Cli(cli::CliSource),
}

impl HerdrSource for AnySource {
    async fn snapshot(&self) -> Result<Vec<PaneSnapshot>> {
        match self {
            Self::Socket(s) => s.snapshot().await,
            Self::Cli(c) => c.snapshot().await,
        }
    }
}
