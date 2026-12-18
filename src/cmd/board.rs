use std::path::Path;

use anyhow::Result;

use crate::config::Config;
use crate::core::board::render_board;
use crate::herdr::HerdrSource;

pub async fn run(config_path: &Path) -> Result<()> {
    let cfg = Config::load(config_path)?;
    let panes = super::herdr_source(&cfg)?.snapshot().await?;
    print!("{}", render_board(&cfg.machine, &panes));
    Ok(())
}
