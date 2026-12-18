//! herdr JSON socket API: newline-delimited JSON requests/responses over a
//! Unix socket (`$HERDR_SOCKET_PATH`, default `~/.config/herdr/herdr.sock`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::{parse, HerdrSource};
use crate::core::model::PaneSnapshot;

const TIMEOUT: Duration = Duration::from_secs(5);

pub struct SocketSource {
    pub path: PathBuf,
    pub workspaces: Vec<String>,
    next_id: AtomicU64,
}

impl SocketSource {
    pub fn new(path: PathBuf, workspaces: Vec<String>) -> Self {
        Self {
            path,
            workspaces,
            next_id: AtomicU64::new(1),
        }
    }

    /// One request per connection: simplest thing that survives herdr restarts.
    pub async fn request(&self, method: &str) -> Result<Value> {
        let id = format!(
            "herdr-buzz:{}",
            self.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let fut = async {
            let stream = UnixStream::connect(&self.path)
                .await
                .with_context(|| format!("connecting to herdr socket {}", self.path.display()))?;
            let (read, mut write) = stream.into_split();
            let mut line = json!({"id": id, "method": method, "params": {}}).to_string();
            line.push('\n');
            write.write_all(line.as_bytes()).await?;
            let mut reader = BufReader::new(read);
            let mut buf = String::new();
            if reader.read_line(&mut buf).await? == 0 {
                bail!("herdr closed the socket without answering {method}");
            }
            let v: Value = serde_json::from_str(&buf)
                .with_context(|| format!("herdr sent invalid JSON for {method}"))?;
            Ok(v)
        };
        tokio::time::timeout(TIMEOUT, fut)
            .await
            .with_context(|| format!("timed out waiting for herdr {method}"))?
    }
}

impl HerdrSource for SocketSource {
    async fn snapshot(&self) -> Result<Vec<PaneSnapshot>> {
        let ws = parse::workspaces(&self.request("workspace.list").await?)?;
        let panes = parse::panes(&self.request("pane.list").await?, &ws)?;
        Ok(parse::filter_workspaces(panes, &self.workspaces))
    }
}
