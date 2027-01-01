//! Rendering: snapshots -> markdown board, events -> channel message.

use std::collections::HashMap;

use super::hooks::clean;
use super::model::{BridgeEvent, EventKind, PaneSnapshot};
use super::redact::redact;

/// Longest title we put in a message or table cell.
const MAX_TITLE: usize = 80;
/// Longest "what it's waiting on" text in a needs-you message.
const MAX_BLOCKED_DETAIL: usize = 300;
/// Longest first line of a finished agent's final message.
const MAX_FINISHED_DETAIL: usize = 200;

/// Escape characters that would break a markdown table cell or inline text.
fn cell(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '|' => out.push_str("\\|"),
            '\n' | '\r' => out.push(' '),
            '`' | '*' | '_' | '[' | ']' => {
                out.push('\\');
                out.push(ch);
            }
            c => out.push(c),
        }
    }
    out
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
        t.push('…');
        t
    }
}

fn title(p: &PaneSnapshot) -> Option<String> {
    p.title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| cell(&truncate(&redact(t), MAX_TITLE)))
}

/// Agent text for a message: redacted, whitespace flattened, capped, escaped.
fn agent_text(s: &str, max: usize) -> String {
    cell(&clean(&redact(s), max))
}

/// Friendly name: the workspace ("hub") label, plus `/label` for a labelled pane.
pub fn hub(p: &PaneSnapshot) -> String {
    let ws = p.workspace_label.as_deref().unwrap_or(&p.workspace_id);
    match &p.pane_label {
        Some(l) => format!("{ws}/{l}"),
        None => ws.to_string(),
    }
}

/// Sort for display: workspace order, then pane id.
pub fn sorted(panes: &[PaneSnapshot]) -> Vec<&PaneSnapshot> {
    let mut v: Vec<&PaneSnapshot> = panes.iter().filter(|p| p.is_agent()).collect();
    v.sort_by(|a, b| {
        (a.workspace_number.unwrap_or(u32::MAX), &a.pane_id)
            .cmp(&(b.workspace_number.unwrap_or(u32::MAX), &b.pane_id))
    });
    v
}

/// Markdown table of every agent pane. Used by `board` and the canvas.
pub fn render_board(machine: &str, panes: &[PaneSnapshot]) -> String {
    render_board_with(machine, panes, &HashMap::new())
}

/// Like [`render_board`], with per-pane hook details (pane id -> text) shown
/// in the Task column in place of the title.
pub fn render_board_with(
    machine: &str,
    panes: &[PaneSnapshot],
    details: &HashMap<String, String>,
) -> String {
    let rows = sorted(panes);
    let mut out = format!("### Agents on {}\n\n", cell(machine));
    if rows.is_empty() {
        out.push_str("_No agents running._\n");
        return out;
    }
    out.push_str("| | Pane | Agent | State | Task |\n|---|---|---|---|---|\n");
    for p in rows {
        out.push_str(&format!(
            "| {} | {} | {} | {} | {} |\n",
            p.state.emoji(),
            cell(&p.display_name()),
            cell(p.agent.as_deref().unwrap_or("-")),
            p.state,
            match details.get(&p.pane_id) {
                Some(d) => format!("⚠️ {}", agent_text(d, MAX_TITLE)),
                None => title(p).unwrap_or_default(),
            },
        ));
    }
    out
}

/// One line per event: who (hub name), what happened, and why when known
/// (hook note: what a blocked agent waits on; a finished agent's first line).
pub fn render_event(ev: &BridgeEvent) -> String {
    let p = &ev.pane;
    let name = format!("**{}**", cell(&hub(p)));
    let tail = format!(
        " _({} · {})_",
        cell(p.agent.as_deref().unwrap_or("agent")),
        cell(&p.pane_id)
    );
    let detail = ev
        .detail
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty());
    let line = match ev.kind {
        EventKind::Blocked => {
            let what = format!("🔴 {name} needs you");
            match (detail, title(p)) {
                (Some(d), _) => format!("{what}: {}", agent_text(d, MAX_BLOCKED_DETAIL)),
                (None, Some(t)) => format!("{what} · {t}"),
                (None, None) => what,
            }
        }
        EventKind::Finished => {
            let what = format!("{} {name} finished", p.state.emoji());
            let first = detail.and_then(|d| d.lines().map(str::trim).find(|l| !l.is_empty()));
            match (first, title(p)) {
                (Some(l), _) => format!("{what}: “{}”", agent_text(l, MAX_FINISHED_DETAIL)),
                (None, Some(t)) => format!("{what} · {t}"),
                (None, None) => what,
            }
        }
    };
    format!("{line}{tail}")
}

/// Full channel message for one batch of events from a single poll.
pub fn render_message(machine: &str, events: &[BridgeEvent], suppressed: usize) -> String {
    let mut lines: Vec<String> = Vec::with_capacity(events.len() + 1);
    if events.len() == 1 {
        lines.push(format!("`{}` {}", cell(machine), render_event(&events[0])));
    } else {
        lines.push(format!("`{}` agent updates:", cell(machine)));
        lines.extend(events.iter().map(|e| format!("- {}", render_event(e))));
    }
    if suppressed > 0 {
        lines.push(format!(
            "_(+{suppressed} update{} skipped by rate limit)_",
            if suppressed == 1 { "" } else { "s" }
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::AgentState;

    fn pane(id: &str, ws: u32, state: AgentState, title: Option<&str>) -> PaneSnapshot {
        PaneSnapshot {
            pane_id: id.into(),
            workspace_id: format!("w{ws}"),
            workspace_label: Some(format!("ws{ws}")),
            workspace_number: Some(ws),
            pane_label: None,
            agent: Some("claude".into()),
            state,
            title: title.map(Into::into),
        }
    }

    #[test]
    fn board_sorts_by_workspace_and_skips_shells() {
        let mut shell = pane("w1:p9", 1, AgentState::Unknown, None);
        shell.agent = None;
        let md = render_board(
            "box",
            &[
                pane("w2:p1", 2, AgentState::Idle, None),
                shell,
                pane("w1:p1", 1, AgentState::Working, Some("Fix the | pipe")),
            ],
        );
        let expected = "### Agents on box\n\n\
| | Pane | Agent | State | Task |\n|---|---|---|---|---|\n\
| 🟡 | ws1/w1:p1 | claude | working | Fix the \\| pipe |\n\
| ⚪ | ws2/w2:p1 | claude | idle |  |\n";
        assert_eq!(md, expected);
    }

    #[test]
    fn empty_board() {
        assert!(render_board("box", &[]).contains("No agents running"));
    }

    #[test]
    fn single_event_message() {
        let ev = BridgeEvent {
            kind: EventKind::Blocked,
            from: Some(AgentState::Working),
            pane: pane("w1:p1", 1, AgentState::Blocked, Some("Deploy")),
            detail: None,
        };
        assert_eq!(
            render_message("box", &[ev], 0),
            "`box` 🔴 **ws1** needs you · Deploy _(claude · w1:p1)_"
        );
    }

    #[test]
    fn multi_event_message_with_suppressed() {
        let a = BridgeEvent {
            kind: EventKind::Finished,
            from: Some(AgentState::Working),
            pane: pane("w1:p1", 1, AgentState::Done, None),
            detail: None,
        };
        let mut b = a.clone();
        b.pane.pane_label = Some("reviewer".into());
        let msg = render_message("box", &[a, b], 3);
        assert_eq!(
            msg,
            "`box` agent updates:\n\
- ✅ **ws1** finished _(claude · w1:p1)_\n\
- ✅ **ws1/reviewer** finished _(claude · w1:p1)_\n\
_(+3 updates skipped by rate limit)_"
        );
    }

    #[test]
    fn hook_detail_in_message_and_board() {
        let ev = BridgeEvent {
            kind: EventKind::Blocked,
            from: Some(AgentState::Working),
            pane: pane("w1:p1", 1, AgentState::Blocked, None),
            detail: Some("Claude needs your permission to use *Bash*".into()),
        };
        assert_eq!(
            render_message("box", std::slice::from_ref(&ev), 0),
            "`box` 🔴 **ws1** needs you: Claude needs your permission to use \\*Bash\\* _(claude · w1:p1)_"
        );
        let details = HashMap::from([("w1:p1".to_string(), "Allow | rm?".to_string())]);
        let md = render_board_with("box", &[ev.pane], &details);
        assert!(md.contains("| ⚠️ Allow \\| rm? |"), "{md}");
    }

    #[test]
    fn finished_shows_first_line_and_everything_is_redacted() {
        let ev = BridgeEvent {
            kind: EventKind::Finished,
            from: Some(AgentState::Working),
            pane: pane("w1:p1", 1, AgentState::Done, None),
            detail: Some(
                "\n  Deployed v2 with GH=ghp_abcdefghijklmnopqrstuvwxyz0123\n\nDetails below…"
                    .into(),
            ),
        };
        assert_eq!(
            render_event(&ev),
            "✅ **ws1** finished: “Deployed v2 with GH=\\[redacted token\\]” _(claude · w1:p1)_"
        );
        let blocked = BridgeEvent {
            kind: EventKind::Blocked,
            detail: Some(format!("Bash: {}", "y".repeat(400))),
            ..ev
        };
        let line = render_event(&blocked);
        assert!(
            line.contains(&format!("{}…", "y".repeat(MAX_BLOCKED_DETAIL - 7))),
            "{line}"
        );
    }

    #[test]
    fn long_titles_are_truncated_and_markdown_escaped() {
        let long = "x".repeat(200);
        let p = pane("w1:p1", 1, AgentState::Working, Some(&long));
        let t = title(&p).unwrap();
        assert_eq!(t.chars().count(), MAX_TITLE);
        assert!(t.ends_with('…'));
        assert_eq!(cell("a*b_[c]`"), "a\\*b\\_\\[c\\]\\`");
    }
}
