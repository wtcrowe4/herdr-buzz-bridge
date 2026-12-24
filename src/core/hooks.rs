//! Claude Code hook notes: why an agent is blocked, what it said when it
//! stopped. Written by `herdr-buzz hook`, read by the daemon to enrich
//! messages and the board. Pure: parsing, cleaning, freshness rules.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::model::{BridgeEvent, EventKind};

/// Longest note text kept in the spool.
pub const MAX_STORED: usize = 4000;
/// Without a known turn start, a note older than this is ignored.
pub const FALLBACK_MAX_AGE_SECS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookKind {
    /// Claude Code Notification: needs permission / waiting for input.
    Notification,
    /// Claude Code Stop: the main turn ended. (SubagentStop is not recorded:
    /// a subagent's last words would mislabel the pane.)
    Stop,
}

/// One hook note for one pane (the newest replaces the previous).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookNote {
    pub pane_id: String,
    pub kind: HookKind,
    pub text: String,
    /// Unix seconds when the hook ran.
    pub at: u64,
    /// Distinguishes notes written in the same second with identical text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// Collapse whitespace to single spaces, trim, cap at `max` chars.
pub fn clean(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        flat
    } else {
        let mut t: String = flat.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// Like [`clean`] but keeps line breaks (for answers posted as replies):
/// trailing spaces dropped, runs of blank lines collapsed to one, capped.
pub fn tidy(text: &str, max: usize) -> String {
    let mut out = String::new();
    let mut blank = 0;
    for line in text.trim().lines() {
        let line = line.trim_end();
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        out.push_str(line);
        out.push('\n');
    }
    let out = out.trim_end();
    if out.chars().count() <= max {
        out.to_string()
    } else {
        let mut t: String = out.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

/// What the agent is waiting to do: the last main-thread `tool_use` in a
/// transcript tail, as `Tool: key input` (command, file, question, URL…).
/// Used to say what a permission prompt or question is about.
pub fn pending_tool(jsonl_tail: &str) -> Option<String> {
    jsonl_tail.lines().rev().find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        if v.get("type")?.as_str()? != "assistant"
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            return None;
        }
        let blocks = v.get("message")?.get("content")?.as_array()?;
        let tool = blocks
            .iter()
            .rev()
            .find(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))?;
        let name = tool.get("name")?.as_str()?;
        let input = tool.get("input");
        let field = |k: &str| {
            input
                .and_then(|i| i.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        };
        let question = input
            .and_then(|i| i.get("questions"))
            .and_then(Value::as_array)
            .and_then(|q| q.first())
            .and_then(|q| q.get("question"))
            .and_then(Value::as_str);
        let detail = question
            .or_else(|| field("command"))
            .or_else(|| field("file_path"))
            .or_else(|| field("url"))
            .or_else(|| field("pattern"))
            .or_else(|| field("description"))
            .or_else(|| field("prompt"))
            .map(str::to_string)
            .or_else(|| input.map(Value::to_string));
        Some(match detail {
            Some(d) => format!("{name}: {}", clean(&d, 600)),
            None => name.to_string(),
        })
    })
}

/// Notification types that mean the agent is waiting on a human.
const NEEDS_YOU: &[&str] = &[
    "permission_prompt",
    "idle_prompt",
    "elicitation_dialog",
    "elicitation_url_dialog",
    "agent_needs_input",
];

/// What a hook invocation carries, read from Claude Code's stdin JSON.
#[derive(Debug, PartialEq, Eq)]
pub struct HookInput {
    pub kind: HookKind,
    /// Text the event itself carries (Notification `message`, Stop
    /// `last_assistant_message`), if any.
    pub text: Option<String>,
    /// Transcript to fall back on for Stop when the event carries no text.
    pub transcript_path: Option<String>,
}

/// Parse hook stdin. `None` for events we don't record (not an error: the
/// hook must stay silent and exit 0 whatever it is given).
pub fn parse_hook_input(v: &Value) -> Option<HookInput> {
    let s = |k: &str| {
        v.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_string)
    };
    let kind = match s("hook_event_name")?.as_str() {
        "Notification" => HookKind::Notification,
        "Stop" => HookKind::Stop,
        _ => return None,
    };
    // Only notifications that mean "the agent is waiting on you"; auth and
    // quota notices would otherwise be shown as the reason a pane is blocked.
    if kind == HookKind::Notification {
        if let Some(t) = s("notification_type") {
            if !NEEDS_YOU.contains(&t.as_str()) {
                return None;
            }
        }
    }
    let text = match kind {
        HookKind::Notification => s("message"),
        HookKind::Stop => s("last_assistant_message"),
    };
    Some(HookInput {
        kind,
        text,
        transcript_path: s("transcript_path"),
    })
}

/// Last main-thread assistant text in a Claude Code transcript (JSONL).
/// Takes the transcript tail; sidechain (subagent) lines are skipped.
pub fn last_assistant_text(jsonl_tail: &str) -> Option<String> {
    jsonl_tail.lines().rev().find_map(|line| {
        let v: Value = serde_json::from_str(line).ok()?;
        if v.get("type")?.as_str()? != "assistant"
            || v.get("isSidechain").and_then(Value::as_bool) == Some(true)
        {
            return None;
        }
        let blocks = v.get("message")?.get("content")?.as_array()?;
        let text: Vec<&str> = blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect();
        let joined = text.join(" ");
        (!joined.trim().is_empty()).then_some(joined)
    })
}

/// Notes by pane id.
pub type Notes = HashMap<String, HookNote>;

/// Notes plus when each pane's current turn started, so a note from an
/// earlier turn is never attached to a new event.
#[derive(Debug, Clone, Copy)]
pub struct NoteBook<'a> {
    pub notes: &'a Notes,
    /// Unix seconds each pane was last seen entering `working`.
    pub turn_start: &'a HashMap<String, u64>,
    pub now: u64,
}

impl NoteBook<'_> {
    /// The note to show for this pane in this situation, if it is current.
    pub fn detail(&self, pane_id: &str, want: HookKind) -> Option<String> {
        let note = self.notes.get(pane_id).filter(|n| n.kind == want)?;
        let fresh = match self.turn_start.get(pane_id) {
            Some(start) => note.at >= *start,
            None => self.now.saturating_sub(note.at) <= FALLBACK_MAX_AGE_SECS,
        };
        fresh.then(|| note.text.clone())
    }

    /// Detail for a transition: blocked <- Notification, finished <- Stop.
    pub fn for_event(&self, ev: &BridgeEvent) -> Option<String> {
        let want = match ev.kind {
            EventKind::Blocked => HookKind::Notification,
            EventKind::Finished => HookKind::Stop,
        };
        self.detail(&ev.pane.pane_id, want)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_notification_and_stop() {
        let n = parse_hook_input(&json!({
            "hook_event_name": "Notification",
            "message": "Claude needs your permission to use Bash",
            "transcript_path": "/t.jsonl"
        }))
        .unwrap();
        assert_eq!(n.kind, HookKind::Notification);
        assert_eq!(
            n.text.as_deref(),
            Some("Claude needs your permission to use Bash")
        );

        let s = parse_hook_input(&json!({
            "hook_event_name": "Stop",
            "transcript_path": "/t.jsonl"
        }))
        .unwrap();
        assert_eq!(s.kind, HookKind::Stop);
        assert_eq!(s.text, None);
        assert_eq!(s.transcript_path.as_deref(), Some("/t.jsonl"));

        let s = parse_hook_input(&json!({
            "hook_event_name": "Stop",
            "last_assistant_message": "  All done.  "
        }))
        .unwrap();
        assert_eq!(s.text.as_deref(), Some("All done."));
    }

    #[test]
    fn ignores_other_events_and_garbage() {
        assert_eq!(
            parse_hook_input(&json!({"hook_event_name": "PreToolUse"})),
            None
        );
        assert_eq!(parse_hook_input(&json!({})), None);
        assert_eq!(
            parse_hook_input(
                &json!({"hook_event_name": "SubagentStop", "last_assistant_message": "x"})
            ),
            None
        );
        assert_eq!(
            parse_hook_input(&json!({
                "hook_event_name": "Notification",
                "notification_type": "auth_success",
                "message": "Signed in"
            })),
            None
        );
        assert!(parse_hook_input(&json!({
            "hook_event_name": "Notification",
            "notification_type": "permission_prompt",
            "message": "Claude needs your permission to use Bash"
        }))
        .is_some());
        assert_eq!(parse_hook_input(&json!([1, 2])), None);
    }

    #[test]
    fn transcript_tail_picks_last_main_thread_text() {
        let tail = [
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"first"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"final answer"},{"type":"tool_use"}]}}),
            json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"subagent"}]}}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"hmm"}]}}),
            json!({"type":"user","message":{"content":"thanks"}}),
        ]
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\n");
        // A truncated first line (tail cut mid-line) is skipped, not fatal.
        let tail = format!("{{\"type\":\"assis\n{tail}");
        assert_eq!(last_assistant_text(&tail).as_deref(), Some("final answer"));
        assert_eq!(last_assistant_text(""), None);
    }

    #[test]
    fn clean_flattens_and_caps() {
        assert_eq!(clean("  a\n\n b\tc ", 10), "a b c");
        let c = clean(&"x".repeat(500), 160);
        assert_eq!(c.chars().count(), 160);
        assert!(c.ends_with('…'));
    }

    #[test]
    fn tidy_keeps_lines() {
        assert_eq!(tidy("  a  \n\n\n\nb\n  c\n\n", 100), "a\n\nb\n  c");
        assert_eq!(tidy("abcdef", 4), "abc…");
    }

    #[test]
    fn pending_tool_says_what_is_waiting() {
        let line = |content: serde_json::Value| {
            json!({"type":"assistant","message":{"content":content}}).to_string()
        };
        let bash = line(json!([{"type":"text","text":"pushing"},
            {"type":"tool_use","name":"Bash","input":{"command":"git push origin main","description":"Push"}}]));
        assert_eq!(
            pending_tool(&bash).as_deref(),
            Some("Bash: git push origin main")
        );
        let ask = line(json!([{"type":"tool_use","name":"AskUserQuestion",
            "input":{"questions":[{"question":"Which branch should I deploy?","options":[]}]}}]));
        assert_eq!(
            pending_tool(&format!("{bash}\n{ask}")).as_deref(),
            Some("AskUserQuestion: Which branch should I deploy?")
        );
        let edit = line(
            json!([{"type":"tool_use","name":"Edit","input":{"file_path":"/x/y.rs","old_string":"a"}}]),
        );
        assert_eq!(pending_tool(&edit).as_deref(), Some("Edit: /x/y.rs"));
        let odd = line(json!([{"type":"tool_use","name":"mcp__x__do","input":{"n":1}}]));
        assert_eq!(
            pending_tool(&odd).as_deref(),
            Some(r#"mcp__x__do: {"n":1}"#)
        );
        let text_only = line(json!([{"type":"text","text":"hi"}]));
        assert_eq!(pending_tool(&text_only), None);
        assert_eq!(pending_tool(""), None);
    }

    fn note(kind: HookKind, at: u64) -> HookNote {
        HookNote {
            pane_id: "p1".into(),
            kind,
            text: "why".into(),
            at,
            id: None,
        }
    }

    fn book<'a>(notes: &'a Notes, turns: &'a HashMap<String, u64>) -> NoteBook<'a> {
        NoteBook {
            notes,
            turn_start: turns,
            now: 1000,
        }
    }

    #[test]
    fn notes_from_an_earlier_turn_are_ignored() {
        let notes = Notes::from([("p1".into(), note(HookKind::Stop, 900))]);
        let turns = HashMap::from([("p1".to_string(), 950)]);
        let nb = book(&notes, &turns);
        assert_eq!(nb.detail("p1", HookKind::Stop), None, "older than turn");
        let turns = HashMap::from([("p1".to_string(), 900)]);
        let nb = book(&notes, &turns);
        assert_eq!(nb.detail("p1", HookKind::Stop).as_deref(), Some("why"));
        assert_eq!(nb.detail("p1", HookKind::Notification), None, "wrong kind");
    }

    #[test]
    fn without_turn_start_only_recent_notes_count() {
        let none = HashMap::new();
        let notes = Notes::from([("p1".into(), note(HookKind::Notification, 1000 - 120))]);
        assert!(book(&notes, &none)
            .detail("p1", HookKind::Notification)
            .is_some());
        let notes = Notes::from([("p1".into(), note(HookKind::Notification, 1000 - 121))]);
        assert!(book(&notes, &none)
            .detail("p1", HookKind::Notification)
            .is_none());
    }
}
