//! `daemon`: poll herdr, diff, throttle, post. Reconnects to the relay with
//! backoff and keeps a small queue of undelivered messages meanwhile.

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use tokio::signal::unix::{signal, SignalKind};

use crate::buzz::relay::RelayClient;
use crate::buzz::BuzzSink;
use crate::config::{load_keys, Config};
use crate::core::bridge::Bridge;
use crate::herdr::HerdrSource;

/// Undelivered messages kept while the relay is down; oldest dropped first.
const MAX_PENDING: usize = 20;
const MAX_BACKOFF: Duration = Duration::from_secs(120);

pub async fn run(config_path: &Path, dry_run: bool) -> Result<()> {
    let cfg = Config::load(config_path)?;
    let source = super::herdr_source(&cfg)?;
    let mut bridge = Bridge::new(cfg.machine.clone(), cfg.throttle.to_config());
    let mut out = if dry_run {
        Outbox::Dry
    } else {
        Outbox::Relay(Box::new(RelayOutbox::new(&cfg)?))
    };

    let mut tick = tokio::time::interval(Duration::from_secs(cfg.herdr.poll_interval_secs));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut term = signal(SignalKind::terminate())?;
    let mut herdr_down = false;

    eprintln!(
        "herdr-buzz daemon: machine={} poll={}s{}",
        cfg.machine,
        cfg.herdr.poll_interval_secs,
        if dry_run { " (dry run)" } else { "" }
    );

    loop {
        let wake = tokio::select! {
            _ = tick.tick() => Wake::Tick,
            r = out.pump() => Wake::Relay(r),
            _ = tokio::signal::ctrl_c() => Wake::Shutdown,
            _ = term.recv() => Wake::Shutdown,
        };
        match wake {
            Wake::Shutdown => {
                eprintln!("shutting down");
                out.shutdown().await;
                return Ok(());
            }
            Wake::Relay(Err(e)) => out.disconnected(&e),
            Wake::Relay(Ok(())) => {}
            Wake::Tick => {
                match source.snapshot().await {
                    Ok(panes) => {
                        if herdr_down {
                            eprintln!("herdr reachable again");
                            herdr_down = false;
                        }
                        if let Some(msg) = bridge.step(&panes, Instant::now()) {
                            out.enqueue(msg);
                        }
                    }
                    Err(e) => {
                        if !herdr_down {
                            eprintln!("herdr snapshot failed: {e:#}");
                            herdr_down = true;
                        }
                    }
                }
                out.flush().await;
            }
        }
    }
}

enum Wake {
    Tick,
    Relay(Result<()>),
    Shutdown,
}

enum Outbox {
    /// `--dry-run`: print instead of posting.
    Dry,
    Relay(Box<RelayOutbox>),
}

impl Outbox {
    fn enqueue(&mut self, msg: String) {
        match self {
            Self::Dry => println!("--- would post ---\n{msg}\n"),
            Self::Relay(r) => r.enqueue(msg),
        }
    }

    async fn flush(&mut self) {
        if let Self::Relay(r) = self {
            r.flush().await;
        }
    }

    /// Resolves when the relay connection has something to say.
    async fn pump(&mut self) -> Result<()> {
        match self {
            Self::Relay(r) => match r.client.as_mut() {
                Some(c) => c.pump().await,
                None => std::future::pending().await,
            },
            Self::Dry => std::future::pending().await,
        }
    }

    fn disconnected(&mut self, e: &anyhow::Error) {
        if let Self::Relay(r) = self {
            r.drop_client(e);
        }
    }

    async fn shutdown(self) {
        if let Self::Relay(r) = self {
            if let Some(c) = r.client {
                c.close().await;
            }
        }
    }
}

struct RelayOutbox {
    relay_url: String,
    channel: uuid::Uuid,
    display_name: String,
    keys: nostr::Keys,
    client: Option<RelayClient>,
    pending: VecDeque<String>,
    backoff: Duration,
    next_attempt: Instant,
}

impl RelayOutbox {
    fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            relay_url: cfg.buzz.relay_url.clone(),
            channel: cfg.channel_uuid()?,
            display_name: cfg.buzz.display_name.clone(),
            keys: load_keys(&cfg.buzz.key_file).context("loading bot key")?,
            client: None,
            pending: VecDeque::new(),
            backoff: Duration::from_secs(1),
            next_attempt: Instant::now(),
        })
    }

    fn enqueue(&mut self, msg: String) {
        if self.pending.len() >= MAX_PENDING {
            self.pending.pop_front();
            eprintln!("relay backlog full; dropped oldest message");
        }
        self.pending.push_back(msg);
    }

    fn drop_client(&mut self, e: &anyhow::Error) {
        if self.client.take().is_some() {
            eprintln!("relay connection lost: {e:#}");
        }
    }

    async fn ensure_connected(&mut self) -> bool {
        if self.client.is_some() {
            return true;
        }
        if Instant::now() < self.next_attempt {
            return false;
        }
        match RelayClient::connect(&self.relay_url, self.keys.clone(), self.channel).await {
            Ok(mut c) => {
                eprintln!("connected to relay as {}", c.public_key().to_hex());
                if let Err(e) = c.publish_profile(&self.display_name).await {
                    eprintln!("warning: {e:#}");
                }
                if let Err(e) = c.announce_membership().await {
                    eprintln!(
                        "warning: {e:#} (fine if already a member; private channels need an admin to add the bot)"
                    );
                }
                self.client = Some(c);
                self.backoff = Duration::from_secs(1);
                true
            }
            Err(e) => {
                eprintln!(
                    "relay connect failed: {e:#}; retrying in {}s",
                    self.backoff.as_secs()
                );
                self.next_attempt = Instant::now() + self.backoff;
                self.backoff = (self.backoff * 2).min(MAX_BACKOFF);
                false
            }
        }
    }

    async fn flush(&mut self) {
        // Connect eagerly so the profile and channel membership are published
        // at startup, not at the first transition.
        if !self.ensure_connected().await {
            return;
        }
        while let Some(msg) = self.pending.front() {
            let Some(client) = self.client.as_mut() else {
                return;
            };
            match client.post_message(msg).await {
                Ok(()) => {
                    eprintln!("posted: {}", msg.lines().next().unwrap_or_default());
                    self.pending.pop_front();
                }
                Err(e) => {
                    // Rejections (e.g. not allowed to post) would loop forever; drop them.
                    let text = format!("{e:#}");
                    if text.contains("relay rejected event") {
                        eprintln!("message rejected, dropping: {text}");
                        self.pending.pop_front();
                    } else {
                        self.drop_client(&e);
                        return;
                    }
                }
            }
        }
    }
}
