//! `doctor`: check everything the daemon needs, print one line per check.

use std::path::Path;

use anyhow::{bail, Result};
use nostr::ToBech32;

use crate::buzz::relay::{Membership, RelayClient};
use crate::buzz::BuzzSink;
use crate::config::{check_key_permissions, load_keys, Config};
use crate::core::canvas::begin_marker;
use crate::herdr::HerdrSource;

#[derive(Default)]
struct Report {
    failures: usize,
    warnings: usize,
}

impl Report {
    fn ok(&self, msg: impl AsRef<str>) {
        println!("  ok    {}", msg.as_ref());
    }
    fn warn(&mut self, msg: impl AsRef<str>) {
        self.warnings += 1;
        println!("  WARN  {}", msg.as_ref());
    }
    fn fail(&mut self, msg: impl AsRef<str>) {
        self.failures += 1;
        println!("  FAIL  {}", msg.as_ref());
    }
}

pub async fn run(config_path: &Path, offline: bool) -> Result<()> {
    let mut r = Report::default();

    let cfg = match Config::load(config_path) {
        Ok(c) => {
            r.ok(format!("config {}", config_path.display()));
            c
        }
        Err(e) => {
            r.fail(format!("{e:#}"));
            bail!("doctor: config unusable (try `herdr-buzz init`)");
        }
    };

    let keys = match check_key_permissions(&cfg.buzz.key_file)
        .and_then(|_| load_keys(&cfg.buzz.key_file))
    {
        Ok(k) => {
            r.ok(format!(
                "bot key {} (mode 600) -> {}",
                cfg.buzz.key_file.display(),
                k.public_key().to_bech32()?
            ));
            Some(k)
        }
        Err(e) => {
            r.fail(format!("{e:#}"));
            None
        }
    };

    let panes = match super::herdr_source(&cfg)?.snapshot().await {
        Ok(panes) => {
            let agents = panes.iter().filter(|p| p.is_agent()).count();
            r.ok(format!(
                "herdr reachable via {:?}: {} panes, {agents} agents",
                cfg.herdr.source,
                panes.len()
            ));
            if agents == 0 {
                r.warn("no agent panes visible (check herdr.workspaces filter)");
            }
            Some(panes)
        }
        Err(e) => {
            r.fail(format!("herdr: {e:#}"));
            None
        }
    };

    check_notify(&mut r, &cfg, panes.as_deref());
    check_inbound(&mut r, &cfg, panes.as_deref());

    if cfg.board.enabled {
        r.ok(format!(
            "live board on (canvas section \"{}\", min {}s between revisions, refresh {}s)",
            cfg.machine, cfg.board.min_interval_secs, cfg.board.refresh_secs
        ));
    } else {
        r.ok("live board off (board.enabled = false)");
    }

    match crate::spool::hooks_dir() {
        Ok(dir) => {
            let notes = crate::spool::read_notes(&dir).len();
            let state = if cfg.buzz.include_hook_text {
                "on"
            } else {
                "off (buzz.include_hook_text = false)"
            };
            r.ok(format!(
                "hook notes {state}; {notes} pane note(s) in {}",
                dir.display()
            ));
        }
        Err(e) => r.warn(format!("hook spool: {e:#}")),
    }

    if offline {
        println!("  skip  relay checks (--offline)");
    } else if let Some(keys) = keys {
        relay_checks(&cfg, keys, &mut r).await?;
    }

    println!("\n{} failure(s), {} warning(s)", r.failures, r.warnings);
    if r.failures > 0 {
        bail!("doctor found problems");
    }
    Ok(())
}

async fn relay_checks(cfg: &Config, keys: nostr::Keys, r: &mut Report) -> Result<()> {
    let channel = cfg.channel_uuid()?;
    let mut client = match RelayClient::connect(&cfg.buzz.relay_url, keys, channel).await {
        Ok(c) => {
            r.ok("relay reachable, NIP-42 auth accepted (bot is on the relay roster)");
            c
        }
        Err(e) => {
            r.fail(format!("relay: {e:#}"));
            return Ok(());
        }
    };
    match client.channel_membership().await {
        Ok(Membership::Member { role }) => r.ok(format!(
            "bot is a channel member (role: {})",
            role.as_deref().unwrap_or("none")
        )),
        Ok(Membership::NotMember) => r.warn(
            "bot is not a channel member yet; the daemon self-adds with role=bot on start \
             (private channels need an admin to add it)",
        ),
        Ok(Membership::Unknown) => {
            r.warn("relay returned no member list for the channel (old relay or wrong channel_id?)")
        }
        Err(e) => r.warn(format!("membership check failed: {e:#}")),
    }
    if cfg.board.enabled {
        match client.get_canvas().await {
            Ok(Some(head)) => r.ok(format!(
                "canvas readable ({} bytes; this host's section {})",
                head.content.len(),
                if head.content.contains(&begin_marker(&cfg.machine)) {
                    "present"
                } else {
                    "not written yet"
                }
            )),
            Ok(None) => r.ok("canvas readable (empty; the daemon will create it)"),
            Err(e) => r.warn(format!("canvas read failed: {e:#}")),
        }
    }
    client.close().await;
    Ok(())
}

/// Which transitions become chat messages, and how many panes that covers now.
fn check_notify(r: &mut Report, cfg: &Config, panes: Option<&[crate::core::model::PaneSnapshot]>) {
    let count = |rules: &[String]| {
        panes
            .map(|ps| {
                let n = ps
                    .iter()
                    .filter(|p| p.is_agent() && crate::core::model::pane_matches(rules, p))
                    .count();
                format!(" ({n} agent pane(s) now)")
            })
            .unwrap_or_default()
    };
    r.ok(format!(
        "chat messages: blocked {:?}{}, finished {:?}{}",
        cfg.notify.blocked_panes,
        count(&cfg.notify.blocked_panes),
        cfg.notify.finished_panes,
        count(&cfg.notify.finished_panes),
    ));
}

/// Inbound (v0.4): say whether it can run and what it would obey.
fn check_inbound(r: &mut Report, cfg: &Config, panes: Option<&[crate::core::model::PaneSnapshot]>) {
    let i = &cfg.inbound;
    if !i.enabled {
        r.ok("inbound commands off ([inbound] enabled = false)");
        return;
    }
    let allowed = panes.map(|ps| {
        ps.iter()
            .filter(|p| p.is_agent() && crate::core::inbound::pane_allowed(&i.panes, p))
            .count()
    });
    r.ok(format!(
        "inbound configured: {} owner(s), {} pane rule(s){}; active only with `daemon --enable-inbound`",
        i.owners.len(),
        i.panes.len(),
        allowed
            .map(|n| format!(" matching {n} agent pane(s) now"))
            .unwrap_or_default()
    ));
    if i.panes.is_empty() {
        r.warn("inbound.panes is empty: only status/board/help will work");
    } else if allowed == Some(0) {
        r.warn("inbound.panes matches no agent pane right now");
    }
    if !on_path(&cfg.herdr.bin) {
        r.warn(format!(
            "herdr binary `{}` not found; prompts would fail (systemd user units often lack ~/.local/bin: set [herdr] bin to an absolute path)",
            cfg.herdr.bin
        ));
    }
}

/// Is `bin` an existing path, or found on `$PATH`?
fn on_path(bin: &str) -> bool {
    if bin.contains('/') {
        return Path::new(bin).is_file();
    }
    std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).any(|d| d.join(bin).is_file()))
        .unwrap_or(false)
}
