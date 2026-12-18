//! Parse herdr API responses (`pane.list`, `workspace.list`). The socket and
//! the CLI print the same envelope: `{"id": .., "result": {..}}` or
//! `{"id": .., "error": {..}}`.

use std::collections::HashMap;

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use serde_json::Value;

use crate::core::model::{AgentState, PaneSnapshot};

#[derive(Debug, Deserialize)]
struct RawPane {
    pane_id: String,
    workspace_id: String,
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    agent_status: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    terminal_title_stripped: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawWorkspace {
    workspace_id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    number: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceInfo {
    pub label: Option<String>,
    pub number: Option<u32>,
}

/// Unwrap the `result` of a response envelope, turning `error` into `Err`.
pub fn result_of(envelope: &Value) -> Result<&Value> {
    if let Some(err) = envelope.get("error") {
        bail!("herdr API error: {err}");
    }
    envelope
        .get("result")
        .ok_or_else(|| anyhow!("herdr response has neither result nor error"))
}

pub fn workspaces(envelope: &Value) -> Result<HashMap<String, WorkspaceInfo>> {
    let list = result_of(envelope)?
        .get("workspaces")
        .cloned()
        .ok_or_else(|| anyhow!("workspace list response missing `workspaces`"))?;
    let raw: Vec<RawWorkspace> =
        serde_json::from_value(list).context("unexpected workspace list shape")?;
    Ok(raw
        .into_iter()
        .map(|w| {
            (
                w.workspace_id,
                WorkspaceInfo {
                    label: w.label,
                    number: w.number,
                },
            )
        })
        .collect())
}

pub fn panes(
    envelope: &Value,
    workspaces: &HashMap<String, WorkspaceInfo>,
) -> Result<Vec<PaneSnapshot>> {
    let list = result_of(envelope)?
        .get("panes")
        .cloned()
        .ok_or_else(|| anyhow!("pane list response missing `panes`"))?;
    let raw: Vec<RawPane> = serde_json::from_value(list).context("unexpected pane list shape")?;
    Ok(raw
        .into_iter()
        .map(|p| {
            let ws = workspaces.get(&p.workspace_id).cloned().unwrap_or_default();
            PaneSnapshot {
                state: p
                    .agent_status
                    .as_deref()
                    .map(AgentState::from_herdr)
                    .unwrap_or(AgentState::Unknown),
                pane_id: p.pane_id,
                workspace_id: p.workspace_id,
                workspace_label: ws.label,
                workspace_number: ws.number,
                pane_label: p.label.filter(|l| !l.is_empty()),
                agent: p.agent.filter(|a| !a.is_empty()),
                title: p.terminal_title_stripped.filter(|t| !t.is_empty()),
            }
        })
        .collect())
}

/// What the user allowed to leave the machine.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    /// Only these workspace labels. Empty = all.
    pub workspaces: Vec<String>,
    /// Keep terminal titles (agents put task names there). Off by default.
    pub include_titles: bool,
}

/// Apply the workspace allowlist and title redaction.
pub fn apply_scope(panes: Vec<PaneSnapshot>, scope: &Scope) -> Vec<PaneSnapshot> {
    let mut panes = filter_workspaces(panes, &scope.workspaces);
    if !scope.include_titles {
        for p in &mut panes {
            p.title = None;
        }
    }
    panes
}

/// Keep panes whose workspace label is in `allow` (empty = keep all).
fn filter_workspaces(panes: Vec<PaneSnapshot>, allow: &[String]) -> Vec<PaneSnapshot> {
    if allow.is_empty() {
        return panes;
    }
    panes
        .into_iter()
        .filter(|p| {
            p.workspace_label
                .as_ref()
                .is_some_and(|l| allow.iter().any(|a| a == l))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn parses_real_capture() {
        let ws = workspaces(&fixture("workspace_list.json")).unwrap();
        let panes = panes(&fixture("pane_list.json"), &ws).unwrap();
        assert_eq!(panes.len(), 12);

        let agents: Vec<_> = panes.iter().filter(|p| p.is_agent()).collect();
        assert_eq!(agents.len(), 8);
        assert!(panes.iter().any(|p| p.state == AgentState::Blocked));
        assert!(panes.iter().any(|p| p.state == AgentState::Working));
        assert!(panes.iter().any(|p| p.state == AgentState::Done));

        let first = &panes[0];
        assert_eq!(first.pane_id, "wC:p1");
        assert_eq!(first.workspace_label.as_deref(), Some("project-a"));
        assert_eq!(first.workspace_number, Some(1));
        assert_eq!(first.agent.as_deref(), Some("claude"));
        assert_eq!(first.title.as_deref(), Some("Refactor parser"));
    }

    #[test]
    fn shell_panes_have_no_agent() {
        let panes = panes(&fixture("pane_list.json"), &HashMap::new()).unwrap();
        let shell = panes.iter().find(|p| p.pane_id == "wC:p2").unwrap();
        assert!(!shell.is_agent());
        assert_eq!(shell.state, AgentState::Unknown);
        assert_eq!(shell.workspace_label, None);
    }

    #[test]
    fn error_envelope_is_an_error() {
        let v = serde_json::json!({"id": "x", "error": {"code": "nope", "message": "bad"}});
        assert!(result_of(&v).unwrap_err().to_string().contains("nope"));
    }

    #[test]
    fn unknown_status_does_not_fail() {
        let v = serde_json::json!({"id": "x", "result": {"panes": [
            {"pane_id": "w1:p1", "workspace_id": "w1", "agent": "codex", "agent_status": "pondering"}
        ]}});
        let p = panes(&v, &HashMap::new()).unwrap();
        assert_eq!(p[0].state, AgentState::Unknown);
    }

    #[test]
    fn workspace_allowlist() {
        let ws = workspaces(&fixture("workspace_list.json")).unwrap();
        let all = panes(&fixture("pane_list.json"), &ws).unwrap();
        let some = filter_workspaces(all.clone(), &["project-b".into()]);
        assert!(!some.is_empty());
        assert!(some
            .iter()
            .all(|p| p.workspace_label.as_deref() == Some("project-b")));
        assert_eq!(filter_workspaces(all.clone(), &[]).len(), all.len());
    }

    #[test]
    fn titles_are_redacted_unless_included() {
        let ws = workspaces(&fixture("workspace_list.json")).unwrap();
        let all = panes(&fixture("pane_list.json"), &ws).unwrap();
        assert!(all.iter().any(|p| p.title.is_some()));

        let redacted = apply_scope(all.clone(), &Scope::default());
        assert!(redacted.iter().all(|p| p.title.is_none()));

        let kept = apply_scope(
            all.clone(),
            &Scope {
                workspaces: vec![],
                include_titles: true,
            },
        );
        assert_eq!(kept, all);
    }
}
