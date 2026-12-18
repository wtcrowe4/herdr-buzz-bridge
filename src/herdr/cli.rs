//! Fallback: shell out to `herdr workspace list` / `herdr pane list`.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::Value;
use tokio::process::Command;

use super::{parse, HerdrSource};
use crate::core::model::PaneSnapshot;

const TIMEOUT: Duration = Duration::from_secs(10);

pub struct CliSource {
    pub bin: String,
    pub workspaces: Vec<String>,
}

impl CliSource {
    async fn run(&self, args: &[&str]) -> Result<Value> {
        let out = tokio::time::timeout(TIMEOUT, Command::new(&self.bin).args(args).output())
            .await
            .with_context(|| format!("timed out running {} {}", self.bin, args.join(" ")))?
            .with_context(|| format!("running {}", self.bin))?;
        if !out.status.success() {
            bail!(
                "{} {} failed: {}",
                self.bin,
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        serde_json::from_slice(&out.stdout).context("herdr CLI printed invalid JSON")
    }
}

impl HerdrSource for CliSource {
    async fn snapshot(&self) -> Result<Vec<PaneSnapshot>> {
        let ws = parse::workspaces(&self.run(&["workspace", "list"]).await?)?;
        let panes = parse::panes(&self.run(&["pane", "list"]).await?, &ws)?;
        Ok(parse::filter_workspaces(panes, &self.workspaces))
    }
}
