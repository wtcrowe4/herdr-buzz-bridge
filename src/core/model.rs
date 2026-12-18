//! Domain types shared by the pure core and the adapters.

use std::fmt;

/// Agent lifecycle state as herdr reports it (`agent_status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AgentState {
    Working,
    Blocked,
    Done,
    Idle,
    Unknown,
}

impl AgentState {
    /// Parse herdr's `agent_status` string. Anything unrecognised is `Unknown`
    /// so a newer herdr cannot crash the bridge.
    pub fn from_herdr(s: &str) -> Self {
        match s {
            "working" => Self::Working,
            "blocked" => Self::Blocked,
            "done" => Self::Done,
            "idle" => Self::Idle,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Idle => "idle",
            Self::Unknown => "unknown",
        }
    }

    pub fn emoji(self) -> &'static str {
        match self {
            Self::Working => "🟡",
            Self::Blocked => "🔴",
            Self::Done => "✅",
            Self::Idle => "⚪",
            Self::Unknown => "▫️",
        }
    }
}

impl fmt::Display for AgentState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One herdr pane at one point in time, reduced to what the bridge needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneSnapshot {
    /// herdr pane id, e.g. `w1:p1`. Stable for the life of the pane.
    pub pane_id: String,
    pub workspace_id: String,
    /// Human workspace label (`workspace list`), if known.
    pub workspace_label: Option<String>,
    /// Workspace position in herdr's sidebar; used for stable ordering.
    pub workspace_number: Option<u32>,
    /// User-assigned pane label, if any.
    pub pane_label: Option<String>,
    /// Detected agent name (`claude`, `codex`, ...). `None` for plain shells.
    pub agent: Option<String>,
    pub state: AgentState,
    /// Terminal title with spinner glyphs stripped; agents often put the task here.
    pub title: Option<String>,
}

impl PaneSnapshot {
    /// Is this pane running an agent we should report on?
    pub fn is_agent(&self) -> bool {
        self.agent.is_some()
    }

    /// Short human name: `workspace/label` or `workspace/pane_id`.
    pub fn display_name(&self) -> String {
        let ws = self
            .workspace_label
            .as_deref()
            .unwrap_or(self.workspace_id.as_str());
        match &self.pane_label {
            Some(label) => format!("{ws}/{label}"),
            None => format!("{ws}/{}", self.pane_id),
        }
    }
}

/// Does `pane` match any rule? Rules: `*` (every pane), `workspace/*`,
/// `workspace/label` as shown on the board, or a pane id. Case-insensitive
/// except for pane ids.
pub fn pane_matches(rules: &[String], pane: &PaneSnapshot) -> bool {
    let display = pane.display_name();
    let ws = pane
        .workspace_label
        .as_deref()
        .unwrap_or(&pane.workspace_id);
    rules.iter().any(|r| {
        let r = r.trim();
        if r == "*" {
            return true;
        }
        if let Some(prefix) = r.strip_suffix("/*") {
            return prefix.eq_ignore_ascii_case(ws);
        }
        r.eq_ignore_ascii_case(&display) || r == pane.pane_id
    })
}

/// What kind of transition happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// Agent now needs a human (permission prompt, question).
    Blocked,
    /// Agent stopped working (working/blocked -> done/idle).
    Finished,
}

/// A transition worth telling the channel about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BridgeEvent {
    pub kind: EventKind,
    pub from: Option<AgentState>,
    pub pane: PaneSnapshot,
    /// Why it is blocked / what it said, from a Claude Code hook note (v0.3).
    /// Only set when `buzz.include_hook_text` is on.
    pub detail: Option<String>,
}
