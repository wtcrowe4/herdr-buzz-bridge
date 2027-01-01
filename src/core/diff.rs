//! Turn two consecutive pane snapshots into bridge events.

use std::collections::HashMap;

use super::model::{AgentState, BridgeEvent, EventKind, PaneSnapshot};

/// Previous snapshot, keyed by pane id.
pub type PaneMap = HashMap<String, PaneSnapshot>;

pub fn index(panes: &[PaneSnapshot]) -> PaneMap {
    panes
        .iter()
        .map(|p| (p.pane_id.clone(), p.clone()))
        .collect()
}

/// Compare `prev` with `next` and return the transitions to report.
///
/// Rules (v0.1):
/// - any state -> `blocked` emits `Blocked` (including a brand-new pane that is
///   already blocked);
/// - `working`/`blocked` -> `done`/`idle` emits `Finished`;
/// - everything else (including panes appearing or disappearing) is silent.
///
/// Only agent panes are considered. Output order follows `next`.
pub fn diff(prev: &PaneMap, next: &[PaneSnapshot]) -> Vec<BridgeEvent> {
    let mut events = Vec::new();
    for pane in next.iter().filter(|p| p.is_agent()) {
        let before = prev.get(&pane.pane_id).map(|p| p.state);
        let kind = match (before, pane.state) {
            (Some(AgentState::Blocked), AgentState::Blocked) => None,
            (_, AgentState::Blocked) => Some(EventKind::Blocked),
            (
                Some(AgentState::Working | AgentState::Blocked),
                AgentState::Done | AgentState::Idle,
            ) => Some(EventKind::Finished),
            _ => None,
        };
        if let Some(kind) = kind {
            events.push(BridgeEvent {
                kind,
                from: before,
                pane: pane.clone(),
                detail: None,
            });
        }
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(id: &str, state: AgentState) -> PaneSnapshot {
        PaneSnapshot {
            pane_id: id.into(),
            workspace_id: "w1".into(),
            workspace_label: Some("ws".into()),
            workspace_number: Some(1),
            pane_label: None,
            agent: Some("claude".into()),
            state,
            title: None,
        }
    }

    fn kinds(prev: &[PaneSnapshot], next: &[PaneSnapshot]) -> Vec<(String, EventKind)> {
        diff(&index(prev), next)
            .into_iter()
            .map(|e| (e.pane.pane_id, e.kind))
            .collect()
    }

    #[test]
    fn working_to_blocked_emits_blocked() {
        let got = kinds(
            &[pane("p1", AgentState::Working)],
            &[pane("p1", AgentState::Blocked)],
        );
        assert_eq!(got, vec![("p1".into(), EventKind::Blocked)]);
    }

    #[test]
    fn blocked_to_blocked_is_silent() {
        let got = kinds(
            &[pane("p1", AgentState::Blocked)],
            &[pane("p1", AgentState::Blocked)],
        );
        assert!(got.is_empty());
    }

    #[test]
    fn working_to_done_and_idle_emit_finished() {
        let got = kinds(
            &[
                pane("p1", AgentState::Working),
                pane("p2", AgentState::Working),
            ],
            &[pane("p1", AgentState::Done), pane("p2", AgentState::Idle)],
        );
        assert_eq!(
            got,
            vec![
                ("p1".into(), EventKind::Finished),
                ("p2".into(), EventKind::Finished)
            ]
        );
    }

    #[test]
    fn blocked_to_done_emits_finished() {
        let got = kinds(
            &[pane("p1", AgentState::Blocked)],
            &[pane("p1", AgentState::Done)],
        );
        assert_eq!(got, vec![("p1".into(), EventKind::Finished)]);
    }

    #[test]
    fn idle_to_done_and_done_to_idle_are_silent() {
        assert!(kinds(
            &[pane("p1", AgentState::Idle)],
            &[pane("p1", AgentState::Done)]
        )
        .is_empty());
        assert!(kinds(
            &[pane("p1", AgentState::Done)],
            &[pane("p1", AgentState::Idle)]
        )
        .is_empty());
    }

    #[test]
    fn new_pane_is_silent_unless_blocked() {
        assert!(kinds(&[], &[pane("p1", AgentState::Working)]).is_empty());
        assert!(kinds(&[], &[pane("p1", AgentState::Done)]).is_empty());
        assert_eq!(
            kinds(&[], &[pane("p1", AgentState::Blocked)]),
            vec![("p1".into(), EventKind::Blocked)]
        );
    }

    #[test]
    fn non_agent_panes_are_ignored() {
        let mut shell = pane("p1", AgentState::Blocked);
        shell.agent = None;
        assert!(kinds(&[], &[shell]).is_empty());
    }

    #[test]
    fn event_carries_previous_state() {
        let ev = diff(
            &index(&[pane("p1", AgentState::Working)]),
            &[pane("p1", AgentState::Done)],
        );
        assert_eq!(ev[0].from, Some(AgentState::Working));
    }
}
