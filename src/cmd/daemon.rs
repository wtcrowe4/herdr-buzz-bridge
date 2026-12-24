//! `daemon`: poll herdr, diff, throttle, post; keep this host's section of the
//! channel canvas current. Reconnects to the relay with backoff and keeps a
//! small queue of undelivered messages meanwhile.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use tokio::signal::unix::{signal, SignalKind};

use crate::buzz::relay::{Membership, RelayClient, BOT_NAME};
use crate::buzz::{sync_canvas, BuzzSink, SyncOutcome};
use crate::config::{load_keys, Config};
use crate::core::bridge::Bridge;
use crate::core::canvas::{board_table, live_body, offline_body, Place, CHEATSHEET_ID};
use crate::core::hooks::{HookKind, HookNote, Notes};
use crate::core::inbound::{self, Decision, Guard, Incoming, Settings, Verb};
use crate::core::model::PaneSnapshot;
use crate::herdr::HerdrSource;
use crate::spool;

/// Undelivered messages kept while the relay is down; oldest dropped first.
const MAX_PENDING: usize = 20;
const MAX_BACKOFF: Duration = Duration::from_secs(120);
/// How long a clean shutdown may spend delivering the "stopped" board.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// Give up waiting for an agent's answer to a channel prompt after this.
const ANSWER_WAIT_SECS: u64 = 2 * 3600;
/// How often to retry an inbound subscription the relay closed.
const RESUBSCRIBE_EVERY: Duration = Duration::from_secs(60);

/// The cheat sheet for this host, from config and the live panes.
fn sheet_text(cfg: &Config, panes: &[PaneSnapshot], inbound_on: bool) -> String {
    let aliases: Vec<String> = inbound::aliases(panes)
        .into_iter()
        .filter(|a| {
            inbound::resolve(panes, a).is_ok_and(|p| inbound::pane_allowed(&cfg.inbound.panes, p))
        })
        .collect();
    inbound::cheat_sheet(&inbound::Sheet {
        machine: &cfg.machine,
        bot_name: &cfg.buzz.display_name,
        aliases: &aliases,
        default_host: cfg.inbound.default_host,
        inbound: inbound_on,
        rate_max: cfg.inbound.rate_max,
        rate_window_secs: cfg.inbound.rate_window_secs,
        max_prompt_chars: cfg.inbound.max_prompt_chars,
        hook_text: cfg.buzz.include_hook_text,
        finished: &cfg.notify.finished_panes,
        extra: &cfg.board.cheatsheet_extra,
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub async fn run(config_path: &Path, dry_run: bool, enable_inbound: bool) -> Result<()> {
    let cfg = Config::load(config_path)?;
    let started_at = unix_now();
    // Inbound needs both switches; say which one is missing.
    let inbound_state = match (cfg.inbound.enabled, enable_inbound, dry_run) {
        (true, true, false) => "on",
        (true, true, true) => "off (not in --dry-run)",
        (true, false, _) => "off (config enabled; start with --enable-inbound)",
        (false, true, _) => "off (--enable-inbound given but [inbound] enabled = false)",
        (false, false, _) => "off",
    };
    let source = super::herdr_source(&cfg)?;
    let mut bridge = Bridge::new(
        cfg.machine.clone(),
        cfg.throttle.to_config(),
        cfg.notify.rules(),
    );
    let mut schedule = cfg.board.enabled.then(|| cfg.board.schedule());
    // Hook notes are only read at all when they may be posted.
    let hooks_dir = if cfg.buzz.include_hook_text {
        Some(spool::hooks_dir()?)
    } else {
        None
    };
    let mut out = if dry_run {
        Outbox::Dry
    } else {
        let mut r = RelayOutbox::new(&cfg)?;
        if inbound_state == "on" {
            r.inbound = Some(InboundState::new(&cfg, &r.keys, started_at)?);
        }
        Outbox::Relay(Box::new(r))
    };
    let mut last_panes: Vec<PaneSnapshot> = Vec::new();
    let mut last_notes = Notes::new();

    let mut tick = tokio::time::interval(Duration::from_secs(cfg.herdr.poll_interval_secs));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut term = signal(SignalKind::terminate())?;
    let mut herdr_down = false;

    eprintln!(
        "herdr-buzz daemon: machine={} poll={}s board={} hook_text={} inbound={}{}",
        cfg.machine,
        cfg.herdr.poll_interval_secs,
        if cfg.board.enabled { "on" } else { "off" },
        if cfg.buzz.include_hook_text {
            "on"
        } else {
            "off"
        },
        inbound_state,
        if dry_run { " (dry run)" } else { "" }
    );

    eprintln!(
        "chat messages: blocked for {:?}, finished for {:?} (board shows every agent)",
        cfg.notify.blocked_panes, cfg.notify.finished_panes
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
                let offline = cfg
                    .board
                    .enabled
                    .then(|| offline_body(&cfg.machine, unix_now()));
                out.shutdown(offline).await;
                return Ok(());
            }
            Wake::Relay(Err(e)) => out.disconnected(&e),
            Wake::Relay(Ok(())) => out.handle_inbound(&last_panes, &last_notes).await,
            Wake::Tick => {
                match source.snapshot().await {
                    Ok(panes) => {
                        if herdr_down {
                            eprintln!("herdr reachable again");
                            herdr_down = false;
                        }
                        let now = Instant::now();
                        let now_unix = unix_now();
                        let notes = hooks_dir
                            .as_deref()
                            .map(spool::read_notes)
                            .unwrap_or_else(Notes::new);
                        if let Some(msg) = bridge.step_with(&panes, now, now_unix, &notes) {
                            out.enqueue(msg);
                        }
                        if let Some(sch) = schedule.as_mut() {
                            let details = bridge.board_details(&panes, &notes, now_unix);
                            let table = board_table(&cfg.machine, &panes, &details);
                            let sheet = cfg
                                .board
                                .cheatsheet
                                .then(|| sheet_text(&cfg, &panes, inbound_state == "on"));
                            let key = format!("{table}{}", sheet.as_deref().unwrap_or(""));
                            if sch.take(&key, now) {
                                out.set_board(live_body(&table, now_unix), sheet);
                            }
                        }
                        last_panes = panes;
                        last_notes = notes;
                    }
                    Err(e) => {
                        if !herdr_down {
                            eprintln!("herdr snapshot failed: {e:#}");
                            herdr_down = true;
                        }
                    }
                }
                out.flush().await;
                out.handle_inbound(&last_panes, &last_notes).await;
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

    /// Replace the canvas section body (and the cheat sheet, when kept) to
    /// deliver; latest wins.
    fn set_board(&mut self, body: String, sheet: Option<String>) {
        match self {
            Self::Dry => {
                if let Some(s) = &sheet {
                    println!("--- would set cheat sheet (top of canvas) ---\n{s}\n");
                }
                println!("--- would set canvas section ---\n{body}\n");
            }
            Self::Relay(r) => {
                r.pending_board = Some(body);
                if sheet.is_some() {
                    r.sheet = sheet;
                }
            }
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

    async fn handle_inbound(&mut self, panes: &[PaneSnapshot], notes: &Notes) {
        if let Self::Relay(r) = self {
            r.handle_inbound(panes, notes).await;
            r.deliver_answers(notes).await;
        }
    }

    fn disconnected(&mut self, e: &anyhow::Error) {
        if let Self::Relay(r) = self {
            r.drop_client(e);
        }
    }

    /// Deliver the "stopped" board (best effort, bounded) and close.
    async fn shutdown(mut self, offline_board: Option<String>) {
        if let Some(body) = offline_board {
            self.set_board(body, None);
        }
        if let Self::Relay(mut r) = self {
            if r.pending_board.is_some()
                && tokio::time::timeout(SHUTDOWN_GRACE, r.flush())
                    .await
                    .is_err()
            {
                eprintln!("shutdown: gave up delivering the final board");
            }
            if let Some(c) = r.client {
                c.close().await;
            }
        }
    }
}

struct RelayOutbox {
    machine: String,
    relay_url: String,
    channel: uuid::Uuid,
    display_name: String,
    keys: nostr::Keys,
    client: Option<RelayClient>,
    pending: VecDeque<String>,
    /// Canvas section body not yet written; only the newest matters.
    pending_board: Option<String>,
    /// Cheat sheet kept at the top of the canvas (written with the board).
    sheet: Option<String>,
    backoff: Duration,
    next_attempt: Instant,
    /// Inbound commands (v0.4); `None` unless both switches are on.
    inbound: Option<InboundState>,
}

/// Everything the inbound path keeps between messages.
struct InboundState {
    settings: Settings,
    guard: Guard,
    herdr_bin: String,
    log: PathBuf,
    since: u64,
    last_subscribe: Option<Instant>,
    /// For the `help` reply (same text as the canvas cheat sheet).
    cfg: Config,
    /// Post the agent's final message back into the command's thread (needs
    /// hook notes: `buzz.include_hook_text`).
    answers: bool,
    hooks_dir: Option<PathBuf>,
    /// Prompts sent from the channel, by pane id, awaiting the agent's answer.
    pending: HashMap<String, PendingAnswer>,
}

/// A channel prompt whose answer has not been posted yet.
struct PendingAnswer {
    command: nostr::Event,
    hub: String,
    sent_at: u64,
    cached_note: Option<HookNote>,
    previous_note: Option<HookNote>,
}

impl PendingAnswer {
    fn is_answer(&self, note: &HookNote) -> bool {
        note.kind == HookKind::Stop
            && note.at >= self.sent_at
            && Some(note) != self.cached_note.as_ref()
            && Some(note) != self.previous_note.as_ref()
    }
}

impl InboundState {
    fn new(cfg: &Config, keys: &nostr::Keys, started_at: u64) -> Result<Self> {
        let i = &cfg.inbound;
        Ok(Self {
            settings: Settings {
                machine: cfg.machine.clone(),
                bot_names: vec![cfg.buzz.display_name.clone(), BOT_NAME.to_string()],
                bot: keys.public_key().to_hex(),
                owners: i.owner_hexes()?.into_iter().collect(),
                panes: i.panes.clone(),
                max_prompt_chars: i.max_prompt_chars,
                default_host: i.default_host,
            },
            guard: Guard::new(started_at, i.max_age_secs, i.rate_max, i.rate_window_secs),
            herdr_bin: cfg.herdr.bin.clone(),
            log: spool::inbound_log_path()?,
            since: started_at,
            last_subscribe: None,
            answers: cfg.buzz.include_hook_text,
            hooks_dir: cfg
                .buzz
                .include_hook_text
                .then(spool::hooks_dir)
                .transpose()?,
            cfg: cfg.clone(),
            pending: HashMap::new(),
        })
    }

    fn audit(&self, ev: &nostr::Event, entry: Audit<'_>) {
        let author = nostr::ToBech32::to_bech32(&ev.pubkey).unwrap_or_else(|_| ev.pubkey.to_hex());
        let id = ev.id.to_hex();
        let line = spool::AuditEntry {
            at: unix_now(),
            event_id: &id,
            author: &author,
            decision: entry.decision,
            reason: entry.reason,
            target: entry.target,
            prompt_chars: entry.prompt_chars,
        };
        eprintln!(
            "inbound: {} {}{}{} from {author}",
            entry.decision,
            entry.target.unwrap_or("-"),
            entry.reason.map(|r| format!(" ({r})")).unwrap_or_default(),
            entry
                .prompt_chars
                .map(|n| format!(" [{n} chars]"))
                .unwrap_or_default(),
        );
        if let Err(e) = spool::append_audit(&self.log, &line) {
            eprintln!("inbound: audit log write failed: {e:#}");
        }
    }
}

/// The variable part of one audit line.
struct Audit<'a> {
    decision: &'a str,
    reason: Option<&'a str>,
    target: Option<&'a str>,
    prompt_chars: Option<usize>,
}

/// Inline-code a pane name for a reply.
fn code(s: &str) -> String {
    format!("`{}`", s.replace('`', "'"))
}

impl RelayOutbox {
    fn new(cfg: &Config) -> Result<Self> {
        Ok(Self {
            machine: cfg.machine.clone(),
            relay_url: cfg.buzz.relay_url.clone(),
            channel: cfg.channel_uuid()?,
            display_name: cfg.buzz.display_name.clone(),
            keys: load_keys(&cfg.buzz.key_file).context("loading bot key")?,
            client: None,
            pending: VecDeque::new(),
            pending_board: None,
            sheet: None,
            backoff: Duration::from_secs(1),
            next_attempt: Instant::now(),
            inbound: None,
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
                // Self-add only when not already a member: re-adding an owner
                // as `bot` is refused ("cannot demote the last owner").
                let member = matches!(c.channel_membership().await, Ok(Membership::Member { .. }));
                if !member {
                    if let Err(e) = c.announce_membership().await {
                        eprintln!("warning: {e:#} (private channels need an admin to add the bot)");
                    }
                }
                self.client = Some(c);
                if let Some(inb) = self.inbound.as_mut() {
                    inb.last_subscribe = None;
                }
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
        self.flush_board().await;
    }

    /// Open (or reopen) the inbound subscription when it is not open.
    async fn ensure_subscribed(&mut self) {
        let (Some(inb), Some(client)) = (self.inbound.as_mut(), self.client.as_mut()) else {
            return;
        };
        if client.inbound_open()
            || inb
                .last_subscribe
                .is_some_and(|t| t.elapsed() < RESUBSCRIBE_EVERY)
        {
            return;
        }
        inb.last_subscribe = Some(Instant::now());
        match client.subscribe_inbound(inb.since).await {
            Ok(()) => eprintln!("inbound: listening for commands"),
            Err(e) => {
                let e = e.context("inbound subscribe");
                self.drop_client(&e);
            }
        }
    }

    /// Handle every queued channel message: decide, act, reply, audit.
    async fn handle_inbound(&mut self, panes: &[PaneSnapshot], notes: &Notes) {
        self.ensure_subscribed().await;
        let (Some(inb), Some(client)) = (self.inbound.as_mut(), self.client.as_mut()) else {
            return;
        };
        for ev in client.take_inbound() {
            if ev.kind != nostr::Kind::Custom(9) {
                continue;
            }
            // The relay checked the signature too; never rely on that alone.
            if ev.verify().is_err() {
                eprintln!("inbound: bad signature on {}, ignored", ev.id.to_hex());
                continue;
            }
            let author = ev.pubkey.to_hex();
            let id = ev.id.to_hex();
            let bot_tag = ["p", inb.settings.bot.as_str()];
            let msg = Incoming {
                id: &id,
                author: &author,
                created_at: ev.created_at.as_secs(),
                content: &ev.content,
                mentions_bot: ev
                    .tags
                    .iter()
                    .any(|t| t.as_slice().iter().take(2).eq(bot_tag.iter())),
            };
            let decision = inbound::decide(&mut inb.guard, &inb.settings, &msg, panes, unix_now());
            let reply = match decision {
                Decision::Ignore => continue,
                Decision::Refuse {
                    reason,
                    reply,
                    target,
                } => {
                    inb.audit(
                        &ev,
                        Audit {
                            decision: "refused",
                            reason: Some(&reason),
                            target: target.as_deref(),
                            prompt_chars: None,
                        },
                    );
                    if !reply {
                        continue;
                    }
                    match target {
                        Some(t) => format!("⛔ {}: {reason}", code(&t)),
                        None => format!("⛔ {reason}"),
                    }
                }
                Decision::Verb(v) => {
                    let machine = &inb.settings.machine;
                    let text = match v {
                        Verb::Status => inbound::status_line(machine, panes),
                        Verb::Board => board_table(machine, panes, &HashMap::new()),
                        Verb::Help => sheet_text(&inb.cfg, panes, true),
                    };
                    let verb = format!("{v:?}").to_lowercase();
                    inb.audit(
                        &ev,
                        Audit {
                            decision: "answered",
                            reason: Some(&verb),
                            target: None,
                            prompt_chars: None,
                        },
                    );
                    text
                }
                Decision::Prompt {
                    pane_id,
                    display,
                    text,
                } => {
                    let chars = text.chars().count();
                    let cached_note = notes.get(&pane_id).cloned();
                    let previous_note = inb
                        .hooks_dir
                        .as_deref()
                        .and_then(|dir| spool::read_notes(dir).remove(&pane_id));
                    let sent_at = unix_now();
                    match crate::herdr::prompt::send(&inb.herdr_bin, &pane_id, &text).await {
                        Ok(()) => {
                            let hub = panes
                                .iter()
                                .find(|p| p.pane_id == pane_id)
                                .map(crate::core::board::hub)
                                .unwrap_or_else(|| display.clone());
                            if inb.answers {
                                // A newer prompt to the same pane replaces the wait.
                                inb.pending.insert(
                                    pane_id.clone(),
                                    PendingAnswer {
                                        command: ev.clone(),
                                        hub,
                                        sent_at,
                                        cached_note,
                                        previous_note,
                                    },
                                );
                            }
                            inb.audit(
                                &ev,
                                Audit {
                                    decision: "prompted",
                                    reason: None,
                                    target: Some(&display),
                                    prompt_chars: Some(chars),
                                },
                            );
                            format!(
                                "📨 sent to {} on {} ({chars} chars){}",
                                code(&display),
                                inb.settings.machine,
                                if inb.answers {
                                    "; its answer will follow here"
                                } else {
                                    ""
                                }
                            )
                        }
                        Err(e) => {
                            let why = format!("{e:#}");
                            inb.audit(
                                &ev,
                                Audit {
                                    decision: "failed",
                                    reason: Some(&why),
                                    target: Some(&display),
                                    prompt_chars: Some(chars),
                                },
                            );
                            format!("⚠️ {}: herdr said {why}", code(&display))
                        }
                    }
                }
            };
            if let Err(e) = client.reply(&ev, &reply).await {
                eprintln!("inbound: reply failed: {e:#}");
            }
        }
    }

    /// Post agents' final messages for prompts sent from the channel: the
    /// pane's Stop note written after the prompt went in.
    async fn deliver_answers(&mut self, notes: &Notes) {
        let (Some(inb), Some(client)) = (self.inbound.as_mut(), self.client.as_mut()) else {
            return;
        };
        if inb.pending.is_empty() {
            return;
        }
        let now = unix_now();
        let ready: Vec<String> = inb
            .pending
            .iter()
            .filter(|(pane, p)| {
                notes.get(*pane).is_some_and(|n| p.is_answer(n))
                    || now.saturating_sub(p.sent_at) > ANSWER_WAIT_SECS
            })
            .map(|(pane, _)| pane.clone())
            .collect();
        for pane in ready {
            let Some(p) = inb.pending.remove(&pane) else {
                continue;
            };
            let Some(note) = notes.get(&pane).filter(|n| p.is_answer(n)) else {
                eprintln!(
                    "inbound: no answer from {} within {ANSWER_WAIT_SECS}s",
                    p.hub
                );
                continue;
            };
            let text = inbound::answer_reply(&p.hub, &inb.settings.machine, &note.text);
            match client.reply(&p.command, &text).await {
                Ok(()) => eprintln!("inbound: posted answer from {}", p.hub),
                Err(e) => eprintln!("inbound: answer reply failed: {e:#}"),
            }
        }
    }

    async fn flush_board(&mut self) {
        let (Some(body), Some(client)) = (self.pending_board.as_ref(), self.client.as_mut()) else {
            return;
        };
        let mut sections = Vec::with_capacity(2);
        if let Some(sheet) = &self.sheet {
            sections.push((CHEATSHEET_ID, sheet.as_str(), Place::Top));
        }
        sections.push((self.machine.as_str(), body.as_str(), Place::Bottom));
        match sync_canvas(client, &sections).await {
            Ok(SyncOutcome::Written) => {
                eprintln!("canvas: board updated");
                self.pending_board = None;
            }
            Ok(SyncOutcome::Unchanged) => self.pending_board = None,
            Ok(SyncOutcome::GaveUp) => {
                eprintln!("canvas: kept losing write races; retrying next poll");
            }
            Err(e) => {
                let text = format!("{e:#}");
                if text.contains("relay rejected event") {
                    // e.g. the bot may not write this channel's canvas.
                    eprintln!("canvas write rejected, dropping: {text}");
                    self.pending_board = None;
                } else {
                    self.drop_client(&e);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::AgentState;
    use std::os::unix::fs::PermissionsExt;

    fn pane(id: &str, label: &str) -> PaneSnapshot {
        PaneSnapshot {
            pane_id: id.into(),
            workspace_id: "w1".into(),
            workspace_label: Some("CW".into()),
            workspace_number: Some(1),
            pane_label: Some(label.into()),
            agent: Some("claude".into()),
            state: AgentState::Idle,
            title: None,
        }
    }

    #[test]
    fn answer_must_be_a_new_stop_even_in_the_same_second() {
        let keys = nostr::Keys::generate();
        let command = buzz_sdk::builders::build_message(
            uuid::Uuid::nil(),
            "prompt",
            None,
            &[],
            false,
            &[],
            &[],
        )
        .unwrap()
        .sign_with_keys(&keys)
        .unwrap();
        let previous = HookNote {
            pane_id: "p1".into(),
            kind: HookKind::Stop,
            text: "Done.".into(),
            at: 42,
            id: Some("first".into()),
        };
        let pending = PendingAnswer {
            command,
            hub: "hub".into(),
            sent_at: 42,
            cached_note: Some(previous.clone()),
            previous_note: Some(previous.clone()),
        };
        assert!(!pending.is_answer(&previous));
        let mut next = previous.clone();
        next.id = Some("second".into());
        assert!(pending.is_answer(&next));
        next.at = 41;
        assert!(!pending.is_answer(&next));
        next.at = 42;
        next.kind = HookKind::Notification;
        assert!(!pending.is_answer(&next));
    }

    /// Owner and stranger @mention the bot through a fake relay; a fake herdr
    /// records what it is asked to do.
    #[tokio::test]
    async fn inbound_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let bot = nostr::Keys::generate();
        let owner = nostr::Keys::generate();
        let stranger = nostr::Keys::generate();
        let key_file = dir.path().join("bot.nsec");
        std::fs::write(&key_file, bot.secret_key().to_secret_hex()).unwrap();
        std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();

        let (herdr, argv_log) = crate::herdr::prompt::tests::fake_herdr(dir.path(), 0, "{}");

        let channel = uuid::Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let started = unix_now();
        let cmd = |who: &nostr::Keys, text: &str| {
            buzz_sdk::builders::build_message(
                channel,
                text,
                None,
                &[bot.public_key().to_hex().as_str()],
                false,
                &[],
                &[],
            )
            .unwrap()
            .sign_with_keys(who)
            .unwrap()
        };
        let secret = "deploy to prod; $(echo hi)";
        let events = vec![
            cmd(&owner, &format!("@Herdr Bot rig api {secret}")),
            cmd(&stranger, "@Herdr Bot rig api rm -rf /"),
            cmd(&owner, "@Herdr Bot rig web go"),
            cmd(&owner, "@Herdr Bot rig status"),
        ];
        let (url, relay) = crate::buzz::relay::tests::fake_relay_with(&[], events.clone()).await;

        let cfg = Config::parse(&format!(
            r#"
machine = "rig"
[herdr]
bin = "{}"
[buzz]
relay_url = "{url}"
channel_id = "{channel}"
key_file = "{}"
include_hook_text = true
[inbound]
enabled = true
owners = ["{}"]
panes = ["CW/api"]
"#,
            herdr,
            key_file.display(),
            nostr::ToBech32::to_bech32(&owner.public_key()).unwrap(),
        ))
        .unwrap();
        let mut out = RelayOutbox::new(&cfg).unwrap();
        let mut inb = InboundState::new(&cfg, &out.keys, started).unwrap();
        inb.log = dir.path().join("inbound.log");
        let hooks_dir = dir.path().join("hooks");
        inb.hooks_dir = Some(hooks_dir.clone());
        out.inbound = Some(inb);

        let panes = vec![pane("w1:p1", "api"), pane("w1:p2", "web")];
        let mut old = HookNote {
            pane_id: "w1:p1".into(),
            kind: HookKind::Stop,
            text: "previous answer".into(),
            at: unix_now() + 60,
            id: Some("previous".into()),
        };
        let cached = Notes::from([(old.pane_id.clone(), old.clone())]);
        old.id = Some("newer previous".into());
        spool::write_note(&hooks_dir, &old).unwrap();
        out.flush().await; // connect, profile, membership
        out.handle_inbound(&panes, &cached).await; // subscribes
        while out.client.as_ref().unwrap().inbox_len() < events.len() {
            tokio::time::timeout(Duration::from_secs(5), out.client.as_mut().unwrap().pump())
                .await
                .unwrap()
                .unwrap();
        }
        out.handle_inbound(&panes, &cached).await;
        out.deliver_answers(&cached).await;
        out.deliver_answers(&spool::read_notes(&hooks_dir)).await;
        assert!(out.inbound.as_ref().unwrap().pending.contains_key("w1:p1"));
        old.id = Some("new answer".into());
        spool::write_note(&hooks_dir, &old).unwrap();
        out.deliver_answers(&spool::read_notes(&hooks_dir)).await;
        assert!(out.inbound.as_ref().unwrap().pending.is_empty());
        out.client.take().unwrap().close().await;

        // herdr got exactly one prompt, as argv, for the allowlisted pane.
        let argv: Vec<String> = std::fs::read_to_string(&argv_log)
            .unwrap()
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        assert_eq!(argv, vec!["agent", "prompt", "w1:p1", secret]);

        // Replies: sent, refused (allowlist), status, answer. Nothing for the stranger.
        let seen = relay.await.unwrap();
        let replies: Vec<&nostr::Event> = seen
            .iter()
            .filter(|e| e.kind.as_u16() == 9 && e.pubkey == bot.public_key())
            .collect();
        assert_eq!(replies.len(), 4, "{replies:#?}");
        assert!(replies[0].content.starts_with("📨 sent to `CW/api` on rig"));
        assert!(replies[1].content.contains("allowlist"));
        assert!(replies[2].content.contains("2 agents"));
        assert!(replies[3].content.contains("previous answer"));
        let stranger_hex = stranger.public_key().to_hex();
        assert!(replies.iter().all(|r| !r
            .tags
            .iter()
            .any(|t| t.as_slice().get(1) == Some(&stranger_hex))));

        // Audit: one line per command, never the prompt text.
        let log = std::fs::read_to_string(dir.path().join("inbound.log")).unwrap();
        let decisions: Vec<String> = log
            .lines()
            .map(|l| {
                serde_json::from_str::<serde_json::Value>(l).unwrap()["decision"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            decisions,
            vec!["prompted", "refused", "refused", "answered"]
        );
        assert!(!log.contains("deploy to prod") && !log.contains("rm -rf"));
        assert!(log.contains(&nostr::ToBech32::to_bech32(&stranger.public_key()).unwrap()));
    }
}
