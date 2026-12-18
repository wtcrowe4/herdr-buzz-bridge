//! TOML config, validation, XDG paths, bot key loading.
//!
//! Real values (relay URL, channel id, key) live only in the user's config dir,
//! never in the repo. See `config.example.toml`.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Deserialize;
use uuid::Uuid;

use crate::core::throttle::ThrottleConfig;

pub const APP_DIR: &str = "herdr-buzz";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Label for this herdr host, shown in every message (e.g. "desktop").
    pub machine: String,
    #[serde(default)]
    pub herdr: HerdrConfig,
    pub buzz: BuzzConfig,
    #[serde(default)]
    pub throttle: ThrottleSection,
    #[serde(default)]
    pub board: BoardSection,
    #[serde(default)]
    pub inbound: InboundSection,
    #[serde(default)]
    pub notify: NotifySection,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    #[default]
    Socket,
    Cli,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HerdrConfig {
    pub source: SourceKind,
    /// Socket path. Default: `$HERDR_SOCKET_PATH`, else `~/.config/herdr/herdr.sock`.
    pub socket: Option<PathBuf>,
    /// herdr binary for `source = "cli"`.
    pub bin: String,
    pub poll_interval_secs: u64,
    /// Only report these workspace labels. Empty = all.
    pub workspaces: Vec<String>,
}

impl Default for HerdrConfig {
    fn default() -> Self {
        Self {
            source: SourceKind::Socket,
            socket: None,
            bin: "herdr".into(),
            poll_interval_secs: 3,
            workspaces: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuzzConfig {
    /// `ws://` or `wss://` relay URL.
    pub relay_url: String,
    /// Channel UUID to post into.
    pub channel_id: String,
    /// File holding the bot's nsec (or hex secret). Must be mode 0600.
    pub key_file: PathBuf,
    #[serde(default = "default_display_name")]
    pub display_name: String,
    /// Post terminal titles (agents put their current task there). Off by
    /// default because titles can leak task names into the channel.
    #[serde(default)]
    pub include_titles: bool,
    /// Attach Claude Code hook notes (`herdr-buzz hook`): the permission
    /// prompt text for blocked agents, the last message for finished ones.
    /// Off by default: it is free text from the agent and can contain
    /// anything (code, paths, customer names).
    #[serde(default)]
    pub include_hook_text: bool,
}

fn default_display_name() -> String {
    "Herdr Bot".into()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ThrottleSection {
    pub cooldown_secs: u64,
    pub max_messages: usize,
    pub window_secs: u64,
}

impl Default for ThrottleSection {
    fn default() -> Self {
        let d = ThrottleConfig::default();
        Self {
            cooldown_secs: d.cooldown.as_secs(),
            max_messages: d.max_messages,
            window_secs: d.window.as_secs(),
        }
    }
}

impl ThrottleSection {
    pub fn to_config(&self) -> ThrottleConfig {
        ThrottleConfig {
            cooldown: Duration::from_secs(self.cooldown_secs),
            max_messages: self.max_messages,
            window: Duration::from_secs(self.window_secs),
        }
    }
}

/// Live board on the channel canvas (v0.2).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct BoardSection {
    /// Keep this host's section of the channel canvas up to date.
    pub enabled: bool,
    /// Fewest seconds between two canvas revisions when the board changes.
    pub min_interval_secs: u64,
    /// Rewrite at least this often even when nothing changed (freshness stamp).
    pub refresh_secs: u64,
    /// Keep a cheat sheet section at the top of the canvas (same text as
    /// `@Herdr Bot help`). With several hosts, turn it on for one only.
    pub cheatsheet: bool,
    /// Extra markdown for the cheat sheet's Notes (accounts, house rules).
    pub cheatsheet_extra: String,
}

impl Default for BoardSection {
    fn default() -> Self {
        Self {
            enabled: true,
            min_interval_secs: 15,
            refresh_secs: 600,
            cheatsheet: false,
            cheatsheet_extra: String::new(),
        }
    }
}

impl BoardSection {
    /// Floor on `min_interval_secs`: every write is a stored canvas revision.
    pub const MIN_INTERVAL_FLOOR: u64 = 5;

    pub fn schedule(&self) -> crate::core::canvas::BoardSchedule {
        crate::core::canvas::BoardSchedule::new(
            Duration::from_secs(self.min_interval_secs),
            Duration::from_secs(self.refresh_secs),
        )
    }
}

/// Which transitions post a chat message. Pane rules as for `inbound.panes`:
/// `*`, `workspace/*`, `workspace/label`, pane id. Empty = never. The board
/// always shows every agent; this only controls chat messages.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NotifySection {
    /// Panes whose `-> blocked` (needs you) transitions are posted.
    pub blocked_panes: Vec<String>,
    /// Panes whose `working -> done/idle` transitions are posted.
    pub finished_panes: Vec<String>,
}

impl Default for NotifySection {
    fn default() -> Self {
        let all = crate::core::bridge::NotifyRules::all();
        Self {
            blocked_panes: all.blocked,
            finished_panes: all.finished,
        }
    }
}

impl NotifySection {
    pub fn rules(&self) -> crate::core::bridge::NotifyRules {
        crate::core::bridge::NotifyRules {
            blocked: self.blocked_panes.clone(),
            finished: self.finished_panes.clone(),
        }
    }
}

/// Inbound commands (v0.4): owners @mention the bot to prompt allowlisted
/// agents. Remote control of agents with shell access, so it is off unless
/// `enabled = true` here AND the daemon runs with `--enable-inbound`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct InboundSection {
    pub enabled: bool,
    /// Pubkeys (npub or hex) whose commands are obeyed. Nobody else.
    pub owners: Vec<String>,
    /// Panes that may receive prompts: `workspace/label` as on the board, a
    /// pane id, or `workspace/*`. Empty = read-only verbs only.
    pub panes: Vec<String>,
    pub max_prompt_chars: usize,
    /// At most `rate_max` commands per owner per `rate_window_secs`.
    pub rate_max: usize,
    pub rate_window_secs: u64,
    /// Ignore commands older than this (and anything sent before start).
    pub max_age_secs: u64,
    /// Single-host setups: let `@Herdr Bot <pane> <text>` skip the machine
    /// name. With several hosts, set it on at most one.
    pub default_host: bool,
}

impl Default for InboundSection {
    fn default() -> Self {
        Self {
            enabled: false,
            owners: Vec::new(),
            panes: Vec::new(),
            max_prompt_chars: 2000,
            rate_max: 5,
            rate_window_secs: 60,
            max_age_secs: 300,
            default_host: false,
        }
    }
}

impl InboundSection {
    /// Owner pubkeys as hex.
    pub fn owner_hexes(&self) -> Result<Vec<String>> {
        self.owners
            .iter()
            .map(|o| {
                nostr::PublicKey::parse(o.trim())
                    .map(|pk| pk.to_hex())
                    .with_context(|| format!("inbound.owners: `{o}` is not an npub or hex pubkey"))
            })
            .collect()
    }

    fn validate(&self) -> Result<()> {
        self.owner_hexes()?;
        if self.enabled && self.owners.is_empty() {
            bail!("inbound.enabled needs at least one inbound.owners entry");
        }
        if !(1..=8000).contains(&self.max_prompt_chars) {
            bail!("inbound.max_prompt_chars must be 1..=8000");
        }
        if self.rate_max == 0 || self.rate_window_secs == 0 {
            bail!("inbound.rate_max and inbound.rate_window_secs must be at least 1");
        }
        if !(30..=3600).contains(&self.max_age_secs) {
            bail!("inbound.max_age_secs must be 30..=3600");
        }
        Ok(())
    }
}

/// `$XDG_CONFIG_HOME` or `~/.config`.
pub fn xdg_config_home() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".config"))
}

pub fn config_dir() -> Result<PathBuf> {
    Ok(xdg_config_home()?.join(APP_DIR))
}

pub fn default_config_path() -> Result<PathBuf> {
    Ok(config_dir()?.join("config.toml"))
}

/// Expand a leading `~/`.
pub fn expand_tilde(p: &Path) -> PathBuf {
    match p.strip_prefix("~") {
        Ok(rest) => match std::env::var_os("HOME") {
            Some(home) => PathBuf::from(home).join(rest),
            None => p.to_path_buf(),
        },
        Err(_) => p.to_path_buf(),
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid config {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text)?;
        cfg.buzz.key_file = expand_tilde(&cfg.buzz.key_file);
        cfg.herdr.socket = cfg.herdr.socket.as_deref().map(expand_tilde);
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        if self.machine.trim().is_empty() {
            bail!("`machine` must not be empty");
        }
        let url = self.buzz.relay_url.as_str();
        if !(url.starts_with("ws://") || url.starts_with("wss://")) {
            bail!("buzz.relay_url must start with ws:// or wss://");
        }
        self.channel_uuid()?;
        if self.herdr.poll_interval_secs == 0 {
            bail!("herdr.poll_interval_secs must be at least 1");
        }
        if self.throttle.max_messages == 0 || self.throttle.window_secs == 0 {
            bail!("throttle.max_messages and throttle.window_secs must be at least 1");
        }
        if self.board.min_interval_secs < BoardSection::MIN_INTERVAL_FLOOR {
            bail!(
                "board.min_interval_secs must be at least {}",
                BoardSection::MIN_INTERVAL_FLOOR
            );
        }
        if self.board.refresh_secs < self.board.min_interval_secs {
            bail!("board.refresh_secs must be at least board.min_interval_secs");
        }
        self.inbound.validate()?;
        Ok(())
    }

    pub fn channel_uuid(&self) -> Result<Uuid> {
        Uuid::parse_str(&self.buzz.channel_id).context("buzz.channel_id must be a UUID")
    }

    pub fn socket_path(&self) -> Result<PathBuf> {
        if let Some(p) = &self.herdr.socket {
            return Ok(p.clone());
        }
        if let Some(p) = std::env::var_os("HERDR_SOCKET_PATH").filter(|p| !p.is_empty()) {
            return Ok(PathBuf::from(p));
        }
        Ok(xdg_config_home()?.join("herdr").join("herdr.sock"))
    }
}

/// Fail if the key file is readable by group/other.
pub fn check_key_permissions(path: &Path) -> Result<()> {
    let meta =
        std::fs::metadata(path).with_context(|| format!("key file {} missing", path.display()))?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        bail!(
            "key file {} has mode {mode:o}; run `chmod 600 {}`",
            path.display(),
            path.display()
        );
    }
    Ok(())
}

/// Load the bot keypair, refusing world/group-readable key files.
pub fn load_keys(path: &Path) -> Result<nostr::Keys> {
    check_key_permissions(path)?;
    let secret = std::fs::read_to_string(path)
        .with_context(|| format!("reading key file {}", path.display()))?;
    nostr::Keys::parse(secret.trim()).context("key file must contain an nsec or hex secret key")
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: &str = r#"
machine = "box"
[buzz]
relay_url = "wss://relay.example.com"
channel_id = "00000000-0000-0000-0000-000000000001"
key_file = "/tmp/does-not-matter.nsec"
"#;

    #[test]
    fn minimal_config_gets_defaults() {
        let c = Config::parse(MIN).unwrap();
        assert_eq!(c.machine, "box");
        assert_eq!(c.herdr.source, SourceKind::Socket);
        assert_eq!(c.herdr.poll_interval_secs, 3);
        assert_eq!(c.buzz.display_name, "Herdr Bot");
        assert!(!c.buzz.include_titles);
        assert!(!c.buzz.include_hook_text);
        assert_eq!(c.throttle.max_messages, 6);
        assert!(c.board.enabled);
        assert_eq!(c.board.min_interval_secs, 15);
        assert_eq!(c.board.refresh_secs, 600);
        assert!(!c.inbound.enabled);
        assert!(c.inbound.owners.is_empty() && c.inbound.panes.is_empty());
        assert_eq!(c.notify.rules(), crate::core::bridge::NotifyRules::all());
        let quiet = Config::parse(&format!("{MIN}\n[notify]\nfinished_panes = []\n")).unwrap();
        assert_eq!(quiet.notify.blocked_panes, vec!["*".to_string()]);
        assert!(quiet.notify.finished_panes.is_empty());
    }

    #[test]
    fn inbound_section() {
        let pk = nostr::Keys::generate().public_key();
        let npub = nostr::ToBech32::to_bech32(&pk).unwrap();
        let ok = format!(
            "{MIN}\n[inbound]\nenabled = true\nowners = [\"{npub}\", \"{}\"]\npanes = [\"CW/*\"]\n",
            pk.to_hex()
        );
        let c = Config::parse(&ok).unwrap();
        assert_eq!(
            c.inbound.owner_hexes().unwrap(),
            vec![pk.to_hex(), pk.to_hex()]
        );
        // Enabled with nobody to obey, or junk owners: refuse to start.
        assert!(Config::parse(&format!("{MIN}\n[inbound]\nenabled = true\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[inbound]\nowners = [\"npub1nope\"]\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[inbound]\nmax_prompt_chars = 0\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[inbound]\nmax_age_secs = 5\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[inbound]\nsend_keys = true\n")).is_err());
    }

    #[test]
    fn example_config_parses() {
        let text =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/config.example.toml"))
                .unwrap();
        Config::parse(&text).unwrap();
    }

    #[test]
    fn rejects_bad_values() {
        assert!(Config::parse(&MIN.replace("wss://", "https://")).is_err());
        assert!(
            Config::parse(&MIN.replace("00000000-0000-0000-0000-000000000001", "general")).is_err()
        );
        assert!(Config::parse(&MIN.replace("\"box\"", "\"  \"")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[throttle]\nmax_messages = 0\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\nsurprise = 1\n")).is_err());
        assert!(Config::parse(&format!("{MIN}\n[board]\nmin_interval_secs = 1\n")).is_err());
        assert!(Config::parse(&format!(
            "{MIN}\n[board]\nmin_interval_secs = 60\nrefresh_secs = 30\n"
        ))
        .is_err());
        assert!(
            !Config::parse(&format!("{MIN}\n[board]\nenabled = false\n"))
                .unwrap()
                .board
                .enabled
        );
    }

    #[test]
    fn tilde_expands() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            expand_tilde(Path::new("~/x/y")),
            PathBuf::from(format!("{home}/x/y"))
        );
        assert_eq!(expand_tilde(Path::new("/abs")), PathBuf::from("/abs"));
    }

    #[test]
    fn key_permissions_are_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bot.nsec");
        let keys = nostr::Keys::generate();
        std::fs::write(&path, keys.secret_key().to_secret_hex()).unwrap();

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(load_keys(&path).is_err());

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(load_keys(&path).unwrap().public_key(), keys.public_key());
    }
}
