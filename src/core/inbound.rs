//! Inbound commands (v0.4): an owner @mentions the bot in the channel and the
//! bridge either answers a read-only verb or hands prompt text to one
//! allowlisted herdr agent. Everything here is pure: no I/O, no clock.
//!
//! Grammar (a kind-9 message in the channel that `p`-tags the bot):
//!
//! ```text
//! @Herdr Bot <machine> <pane> <prompt text…>   send prompt text to one agent
//! @Herdr Bot <machine> status|board|help       read-only, this host only
//! @Herdr Bot status|board|help                 read-only, every host answers
//! ```
//!
//! `<pane>` is a pane id (`w1:p2`), `workspace/label` as on the board, or a
//! bare pane label; it must resolve to exactly one agent pane that is on the
//! pane allowlist.

use std::collections::{HashMap, HashSet, VecDeque};

use super::model::{AgentState, PaneSnapshot};

/// Event ids remembered for de-duplication.
const SEEN_CAP: usize = 2048;
/// How far in the future an event's timestamp may be (clock skew).
const MAX_FUTURE_SECS: u64 = 60;

/// Read-only verbs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Status,
    Board,
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Verb(Verb),
    Prompt { pane: String, text: String },
}

/// Result of parsing a message's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Does not start with a mention of the bot.
    NotAddressed,
    /// Addressed to another host's daemon.
    OtherMachine,
    /// Addressed to this host but malformed.
    Usage(&'static str),
    Cmd(Command),
}

/// Strip a leading mention of the bot: `@<name>` for any of `names`
/// (case-insensitive, must end at whitespace) or a NIP-27 `nostr:npub1…` /
/// `nostr:nprofile1…` reference. `None` if the text does not start with one.
fn strip_mention<'a>(content: &'a str, names: &[String]) -> Option<&'a str> {
    let s = content.trim_start();
    if let Some(rest) = s.strip_prefix("nostr:") {
        if rest.starts_with("npub1") || rest.starts_with("nprofile1") {
            let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
            return Some(&rest[end..]);
        }
        return None;
    }
    let rest = s.strip_prefix('@')?;
    let mut sorted: Vec<&String> = names.iter().collect();
    sorted.sort_by_key(|n| std::cmp::Reverse(n.len()));
    sorted.into_iter().find_map(|name| {
        let head = rest.get(..name.len())?;
        let tail = &rest[name.len()..];
        (head.eq_ignore_ascii_case(name) && tail.chars().next().is_none_or(char::is_whitespace))
            .then_some(tail)
    })
}

fn verb(word: &str) -> Option<Verb> {
    match word.to_ascii_lowercase().as_str() {
        "status" => Some(Verb::Status),
        "board" => Some(Verb::Board),
        "help" => Some(Verb::Help),
        _ => None,
    }
}

/// Split off the first whitespace-delimited token.
fn first_token(s: &str) -> (&str, &str) {
    let s = s.trim_start();
    match s.find(char::is_whitespace) {
        Some(i) => (&s[..i], &s[i..]),
        None => (s, ""),
    }
}

/// Parse a message addressed (or not) to the bot on `machine`.
pub fn parse(content: &str, bot_names: &[String], machine: &str) -> Parsed {
    let Some(rest) = strip_mention(content, bot_names) else {
        return Parsed::NotAddressed;
    };
    let (target, after) = first_token(rest);
    if target.is_empty() {
        return Parsed::NotAddressed;
    }
    if !target.eq_ignore_ascii_case(machine) {
        // `@Herdr Bot status` with no machine: every host answers.
        if after.trim().is_empty() {
            if let Some(v) = verb(target) {
                return Parsed::Cmd(Command::Verb(v));
            }
        }
        return Parsed::OtherMachine;
    }
    let after = after.trim();
    if after.is_empty() {
        return Parsed::Cmd(Command::Verb(Verb::Help));
    }
    if let Some(v) = verb(after) {
        return Parsed::Cmd(Command::Verb(v));
    }
    let (pane, text) = first_token(after);
    let text = text.trim();
    if text.is_empty() {
        return Parsed::Usage("no prompt text after the pane name");
    }
    Parsed::Cmd(Command::Prompt {
        pane: pane.to_string(),
        text: text.to_string(),
    })
}

fn ws_label(p: &PaneSnapshot) -> &str {
    p.workspace_label.as_deref().unwrap_or(&p.workspace_id)
}

/// Is `pane` on the allowlist? Rules: `workspace/label` as shown on the board,
/// a pane id, or `workspace/*` for every pane in a workspace.
pub fn pane_allowed(rules: &[String], pane: &PaneSnapshot) -> bool {
    let display = pane.display_name();
    rules.iter().any(|r| {
        let r = r.trim();
        if let Some(ws) = r.strip_suffix("/*") {
            return ws.eq_ignore_ascii_case(ws_label(pane));
        }
        r.eq_ignore_ascii_case(&display) || r == pane.pane_id
    })
}

/// Find the one pane `token` names: pane id, `workspace/label`, or bare label.
pub fn resolve<'a>(panes: &'a [PaneSnapshot], token: &str) -> Result<&'a PaneSnapshot, String> {
    let hits: Vec<&PaneSnapshot> = panes
        .iter()
        .filter(|p| {
            p.pane_id == token
                || p.display_name().eq_ignore_ascii_case(token)
                || p.pane_label
                    .as_deref()
                    .is_some_and(|l| l.eq_ignore_ascii_case(token))
        })
        .collect();
    match hits.as_slice() {
        [] => Err(format!("no pane `{token}` on this machine")),
        [one] => Ok(one),
        _ => Err(format!(
            "`{token}` matches {} panes; use the pane id",
            hits.len()
        )),
    }
}

/// Prompt text checks: length; no control characters (escape sequences
/// could drive the terminal; a bare CR could submit early); no leading `-`
/// (herdr's CLI reads an argument starting with `--` as an option and has no
/// `--` separator). `\r\n` is normalised to `\n` first.
pub fn clean_prompt(text: &str, max_chars: usize) -> Result<String, String> {
    let text = text.replace("\r\n", "\n");
    let n = text.chars().count();
    if n > max_chars {
        return Err(format!(
            "prompt is {n} characters; the limit is {max_chars}"
        ));
    }
    if text
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err("prompt contains control characters".into());
    }
    if text.starts_with('-') {
        return Err("prompt may not start with `-`".into());
    }
    Ok(text)
}

/// Replay and abuse guards. Lives for the daemon's lifetime.
#[derive(Debug)]
pub struct Guard {
    started_at: u64,
    max_age: u64,
    rate_max: usize,
    rate_window: u64,
    seen: HashSet<String>,
    order: VecDeque<String>,
    rate: HashMap<String, VecDeque<u64>>,
}

impl Guard {
    pub fn new(started_at: u64, max_age: u64, rate_max: usize, rate_window: u64) -> Self {
        Self {
            started_at,
            max_age,
            rate_max,
            rate_window,
            seen: HashSet::new(),
            order: VecDeque::new(),
            rate: HashMap::new(),
        }
    }

    /// `true` the first time an event id is seen.
    pub fn first_sight(&mut self, id: &str) -> bool {
        if !self.seen.insert(id.to_string()) {
            return false;
        }
        self.order.push_back(id.to_string());
        if self.order.len() > SEEN_CAP {
            if let Some(old) = self.order.pop_front() {
                self.seen.remove(&old);
            }
        }
        true
    }

    /// Refuse events from before the daemon started, too old, or from the future.
    pub fn fresh(&self, created_at: u64, now: u64) -> Result<(), String> {
        if created_at < self.started_at {
            return Err("sent before the daemon started".into());
        }
        if now.saturating_sub(created_at) > self.max_age {
            return Err(format!("older than {}s", self.max_age));
        }
        if created_at > now + MAX_FUTURE_SECS {
            return Err("timestamp is in the future".into());
        }
        Ok(())
    }

    /// Per-author sliding window. Records the command when allowed.
    pub fn rate_ok(&mut self, author: &str, now: u64) -> bool {
        let q = self.rate.entry(author.to_string()).or_default();
        while q
            .front()
            .is_some_and(|&t| now.saturating_sub(t) >= self.rate_window)
        {
            q.pop_front();
        }
        if q.len() >= self.rate_max {
            return false;
        }
        q.push_back(now);
        true
    }
}

/// Static inbound settings, from config.
#[derive(Debug, Clone)]
pub struct Settings {
    pub machine: String,
    /// Names the bot answers to after `@` (display name, profile name).
    pub bot_names: Vec<String>,
    /// Bot pubkey, hex.
    pub bot: String,
    /// Owner pubkeys, hex. Nobody else is obeyed.
    pub owners: HashSet<String>,
    /// Pane allowlist rules (see [`pane_allowed`]).
    pub panes: Vec<String>,
    pub max_prompt_chars: usize,
}

/// One channel message, reduced to what the decision needs. The adapter has
/// already verified the signature.
#[derive(Debug, Clone)]
pub struct Incoming<'a> {
    pub id: &'a str,
    /// Author pubkey, hex.
    pub author: &'a str,
    pub created_at: u64,
    pub content: &'a str,
    /// Does the event `p`-tag the bot?
    pub mentions_bot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// Not for us (chatter, another host, our own message, a repeat). Not logged.
    Ignore,
    /// Logged; `reply` says whether to answer in the channel. Strangers and
    /// stale events get no reply.
    Refuse {
        reason: String,
        reply: bool,
        target: Option<String>,
    },
    Verb(Verb),
    Prompt {
        pane_id: String,
        display: String,
        text: String,
    },
}

fn refuse(reason: impl Into<String>, reply: bool, target: Option<String>) -> Decision {
    Decision::Refuse {
        reason: reason.into(),
        reply,
        target,
    }
}

/// Decide what to do with one channel message. `panes` is the latest snapshot.
pub fn decide(
    guard: &mut Guard,
    s: &Settings,
    msg: &Incoming<'_>,
    panes: &[PaneSnapshot],
    now: u64,
) -> Decision {
    if msg.author == s.bot || !msg.mentions_bot {
        return Decision::Ignore;
    }
    let cmd = match parse(msg.content, &s.bot_names, &s.machine) {
        Parsed::NotAddressed | Parsed::OtherMachine => return Decision::Ignore,
        p => p,
    };
    if !guard.first_sight(msg.id) {
        return Decision::Ignore;
    }
    if !s.owners.contains(msg.author) {
        return refuse("author is not an owner", false, None);
    }
    if let Err(why) = guard.fresh(msg.created_at, now) {
        return refuse(why, false, None);
    }
    if !guard.rate_ok(msg.author, now) {
        return refuse("rate limit; wait a minute", true, None);
    }
    let (pane, text) = match cmd {
        Parsed::Usage(why) => return refuse(why, true, None),
        Parsed::Cmd(Command::Verb(v)) => return Decision::Verb(v),
        Parsed::Cmd(Command::Prompt { pane, text }) => (pane, text),
        Parsed::NotAddressed | Parsed::OtherMachine => return Decision::Ignore,
    };
    let p = match resolve(panes, &pane) {
        Ok(p) => p,
        Err(why) => return refuse(why, true, Some(pane)),
    };
    let display = p.display_name();
    if !p.is_agent() {
        return refuse("not an agent pane", true, Some(display));
    }
    if !pane_allowed(&s.panes, p) {
        return refuse("pane is not on the inbound allowlist", true, Some(display));
    }
    if p.state == AgentState::Blocked {
        return refuse(
            "agent is blocked on a prompt; answer it at the machine",
            true,
            Some(display),
        );
    }
    match clean_prompt(&text, s.max_prompt_chars) {
        Ok(text) => Decision::Prompt {
            pane_id: p.pane_id.clone(),
            display,
            text,
        },
        Err(why) => refuse(why, true, Some(display)),
    }
}

/// Reply text for `help`.
pub fn help_text(machine: &str, bot_name: &str) -> String {
    format!(
        "**{bot_name} on {machine}**\n\
         `@{bot_name} {machine} <pane> <text>`: send text to an allowlisted agent \
         (pane id, `workspace/label`, or label)\n\
         `@{bot_name} {machine} status` · `board` · `help`\n\
         `@{bot_name} status`: every host answers"
    )
}

/// One-line summary for `status`.
pub fn status_line(machine: &str, panes: &[PaneSnapshot]) -> String {
    let agents: Vec<&PaneSnapshot> = panes.iter().filter(|p| p.is_agent()).collect();
    let count = |st: AgentState| agents.iter().filter(|p| p.state == st).count();
    format!(
        "**{machine}**: {} agents · 🔴 {} blocked · 🟡 {} working · ✅ {} done · ⚪ {} idle",
        agents.len(),
        count(AgentState::Blocked),
        count(AgentState::Working),
        count(AgentState::Done),
        count(AgentState::Idle),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: &str = "rig";

    fn names() -> Vec<String> {
        vec!["Herdr Bot".into(), "herdr-bot".into()]
    }

    fn pane(id: &str, ws: &str, label: Option<&str>, state: AgentState) -> PaneSnapshot {
        PaneSnapshot {
            pane_id: id.into(),
            workspace_id: "w1".into(),
            workspace_label: Some(ws.into()),
            workspace_number: Some(1),
            pane_label: label.map(Into::into),
            agent: Some("claude".into()),
            state,
            title: None,
        }
    }

    fn prompt(pane: &str, text: &str) -> Parsed {
        Parsed::Cmd(Command::Prompt {
            pane: pane.into(),
            text: text.into(),
        })
    }

    #[test]
    fn grammar() {
        let p = |s: &str| parse(s, &names(), ME);
        assert_eq!(
            p("@Herdr Bot rig w1:p2 run the tests"),
            prompt("w1:p2", "run the tests")
        );
        assert_eq!(
            p("  @herdr bot RIG  CW/api   fix it\nnow "),
            prompt("CW/api", "fix it\nnow")
        );
        assert_eq!(p("@herdr-bot rig w1:p2 go"), prompt("w1:p2", "go"));
        assert_eq!(p("nostr:npub1abcdef rig w1:p2 go"), prompt("w1:p2", "go"));
        assert_eq!(
            p("@Herdr Bot rig status"),
            Parsed::Cmd(Command::Verb(Verb::Status))
        );
        assert_eq!(
            p("@Herdr Bot rig BOARD"),
            Parsed::Cmd(Command::Verb(Verb::Board))
        );
        assert_eq!(p("@Herdr Bot rig"), Parsed::Cmd(Command::Verb(Verb::Help)));
        assert_eq!(
            p("@Herdr Bot status"),
            Parsed::Cmd(Command::Verb(Verb::Status))
        );
        assert_eq!(
            p("@Herdr Bot rig w1:p2"),
            Parsed::Usage("no prompt text after the pane name")
        );
        assert_eq!(p("@Herdr Bot laptop w1:p2 go"), Parsed::OtherMachine);
        assert_eq!(p("@Herdr Bot status please"), Parsed::OtherMachine);
        assert_eq!(p("thanks @Herdr Bot"), Parsed::NotAddressed);
        assert_eq!(p("@Herdr Bots rig status"), Parsed::NotAddressed);
        assert_eq!(p("@Herdr Bot"), Parsed::NotAddressed);
        assert_eq!(p("nostr:note1xyz rig status"), Parsed::NotAddressed);
    }

    #[test]
    fn allowlist_rules() {
        let p = pane("w1:p2", "CW", Some("api"), AgentState::Idle);
        let rules = |r: &[&str]| r.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(pane_allowed(&rules(&["cw/API"]), &p));
        assert!(pane_allowed(&rules(&["w1:p2"]), &p));
        assert!(pane_allowed(&rules(&["CW/*"]), &p));
        assert!(!pane_allowed(&rules(&["Ops/*", "CW/web", "w1:p3"]), &p));
        assert!(!pane_allowed(&[], &p));
        let unlabelled = pane("w1:p3", "CW", None, AgentState::Idle);
        assert!(pane_allowed(&rules(&["CW/w1:p3"]), &unlabelled));
    }

    #[test]
    fn resolution() {
        let panes = vec![
            pane("w1:p1", "CW", Some("api"), AgentState::Idle),
            pane("w2:p1", "Ops", Some("api"), AgentState::Idle),
            pane("w2:p2", "Ops", Some("deploy"), AgentState::Idle),
        ];
        assert_eq!(resolve(&panes, "w1:p1").unwrap().pane_id, "w1:p1");
        assert_eq!(resolve(&panes, "ops/API").unwrap().pane_id, "w2:p1");
        assert_eq!(resolve(&panes, "deploy").unwrap().pane_id, "w2:p2");
        assert!(resolve(&panes, "api").unwrap_err().contains("matches 2"));
        assert!(resolve(&panes, "nope").unwrap_err().contains("no pane"));
    }

    #[test]
    fn prompt_cleaning() {
        assert_eq!(clean_prompt("a\r\nb\tc", 10).unwrap(), "a\nb\tc");
        assert!(clean_prompt("x\u{1b}[2J", 100).is_err());
        assert!(clean_prompt("x\ry", 100).is_err());
        assert!(clean_prompt("\u{3}", 100).is_err());
        assert!(clean_prompt("ééé", 3).is_ok());
        assert!(clean_prompt("--wait now", 100).unwrap_err().contains("`-`"));
        assert!(clean_prompt("use -x", 100).is_ok());
        assert!(clean_prompt("éééé", 3).unwrap_err().contains("limit is 3"));
    }

    #[test]
    fn guard_replay_age_and_rate() {
        let mut g = Guard::new(1_000, 300, 2, 60);
        assert!(g.first_sight("a"));
        assert!(!g.first_sight("a"));
        assert!(g.fresh(999, 1_010).is_err());
        assert!(g.fresh(1_000, 1_301).unwrap_err().contains("older"));
        assert!(g.fresh(1_150, 1_100).is_ok());
        assert!(g.fresh(1_300, 1_100).unwrap_err().contains("future"));
        assert!(g.rate_ok("o", 1_000));
        assert!(g.rate_ok("o", 1_010));
        assert!(!g.rate_ok("o", 1_020));
        assert!(g.rate_ok("other", 1_020));
        assert!(g.rate_ok("o", 1_060));
    }

    #[test]
    fn seen_ids_are_capped() {
        let mut g = Guard::new(0, 300, 5, 60);
        for i in 0..=SEEN_CAP {
            assert!(g.first_sight(&i.to_string()));
        }
        assert_eq!(g.seen.len(), SEEN_CAP);
        assert!(g.first_sight("0"), "oldest id was evicted");
    }

    fn settings() -> Settings {
        Settings {
            machine: ME.into(),
            bot_names: names(),
            bot: "bot".into(),
            owners: ["owner".to_string()].into_iter().collect(),
            panes: vec!["CW/*".into()],
            max_prompt_chars: 50,
        }
    }

    fn msg<'a>(id: &'a str, author: &'a str, content: &'a str) -> Incoming<'a> {
        Incoming {
            id,
            author,
            created_at: 1_000,
            content,
            mentions_bot: true,
        }
    }

    #[test]
    fn decisions() {
        let s = settings();
        let panes = vec![
            pane("w1:p1", "CW", Some("api"), AgentState::Idle),
            pane("w1:p2", "CW", Some("web"), AgentState::Blocked),
            pane("w2:p1", "Ops", Some("deploy"), AgentState::Idle),
            PaneSnapshot {
                agent: None,
                ..pane("w1:p3", "CW", Some("shell"), AgentState::Unknown)
            },
        ];
        let mut g = Guard::new(900, 300, 10, 60);
        let mut d = |m: Incoming<'_>| decide(&mut g, &s, &m, &panes, 1_005);

        assert_eq!(
            d(msg("1", "owner", "@Herdr Bot rig api run tests")),
            Decision::Prompt {
                pane_id: "w1:p1".into(),
                display: "CW/api".into(),
                text: "run tests".into()
            }
        );
        // Same event again (relay resend, reconnect overlap).
        assert_eq!(
            d(msg("1", "owner", "@Herdr Bot rig api run tests")),
            Decision::Ignore
        );
        // Chatter, other hosts, our own posts, no p-tag.
        assert_eq!(d(msg("2", "owner", "lunch?")), Decision::Ignore);
        assert_eq!(
            d(msg("3", "owner", "@Herdr Bot laptop api go")),
            Decision::Ignore
        );
        assert_eq!(
            d(msg("4", "bot", "@Herdr Bot rig api go")),
            Decision::Ignore
        );
        assert_eq!(
            d(Incoming {
                mentions_bot: false,
                ..msg("5", "owner", "@Herdr Bot rig api go")
            }),
            Decision::Ignore
        );
        // Strangers: logged, no reply, even for read-only verbs.
        assert!(matches!(
            d(msg("6", "mallory", "@Herdr Bot rig status")),
            Decision::Refuse { reply: false, .. }
        ));
        // Stale: logged, no reply.
        assert!(matches!(
            d(Incoming {
                created_at: 800,
                ..msg("7", "owner", "@Herdr Bot rig api go")
            }),
            Decision::Refuse { reply: false, .. }
        ));
        assert_eq!(
            d(msg("8", "owner", "@Herdr Bot rig status")),
            Decision::Verb(Verb::Status)
        );
        assert_eq!(
            d(msg("8b", "owner", "@Herdr Bot help")),
            Decision::Verb(Verb::Help)
        );

        let refused = |dec: Decision| match dec {
            Decision::Refuse {
                reason,
                reply: true,
                ..
            } => reason,
            other => panic!("expected a replied refusal, got {other:?}"),
        };
        assert!(refused(d(msg("9", "owner", "@Herdr Bot rig deploy go"))).contains("allowlist"));
        assert!(refused(d(msg("10", "owner", "@Herdr Bot rig web go"))).contains("blocked"));
        assert!(refused(d(msg("11", "owner", "@Herdr Bot rig shell ls"))).contains("not an agent"));
        assert!(refused(d(msg("12", "owner", "@Herdr Bot rig nope go"))).contains("no pane"));
        assert!(refused(d(msg("13", "owner", "@Herdr Bot rig api"))).contains("no prompt"));
        assert!(refused(d(msg(
            "14",
            "owner",
            "@Herdr Bot rig api this prompt is definitely longer than fifty characters"
        )))
        .contains("limit"));
        assert!(
            refused(d(msg("15", "owner", "@Herdr Bot rig api go\u{1b}[A"))).contains("control")
        );
    }

    #[test]
    fn rate_limit_applies_to_owner_commands() {
        let s = settings();
        let panes = vec![pane("w1:p1", "CW", Some("api"), AgentState::Idle)];
        let mut g = Guard::new(900, 300, 2, 60);
        let mut d = |id: &str| {
            decide(
                &mut g,
                &s,
                &msg(id, "owner", "@Herdr Bot rig status"),
                &panes,
                1_005,
            )
        };
        assert_eq!(d("a"), Decision::Verb(Verb::Status));
        assert_eq!(d("b"), Decision::Verb(Verb::Status));
        assert!(
            matches!(d("c"), Decision::Refuse { reply: true, ref reason, .. } if reason.contains("rate"))
        );
    }

    #[test]
    fn status_and_help_text() {
        let panes = vec![
            pane("w1:p1", "CW", Some("api"), AgentState::Idle),
            pane("w1:p2", "CW", Some("web"), AgentState::Blocked),
        ];
        let s = status_line("rig", &panes);
        assert!(s.contains("2 agents") && s.contains("🔴 1 blocked") && s.contains("⚪ 1 idle"));
        assert!(help_text("rig", "Herdr Bot").contains("@Herdr Bot rig status"));
    }
}
