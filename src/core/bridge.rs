//! The daemon's brain: feed it snapshots, get back messages to post.

use std::collections::HashMap;
use std::time::Instant;

use super::board::render_message;
use super::diff::{diff, index, PaneMap};
use super::hooks::{HookKind, NoteBook, Notes};
use super::model::{pane_matches, AgentState, BridgeEvent, EventKind, PaneSnapshot};
use super::throttle::{Throttle, ThrottleConfig};

/// Which transitions become chat messages (pane rules, see [`pane_matches`]).
/// The board is not affected: it always shows every agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotifyRules {
    pub blocked: Vec<String>,
    pub finished: Vec<String>,
}

impl NotifyRules {
    /// Every transition of every pane (the default).
    pub fn all() -> Self {
        Self {
            blocked: vec!["*".into()],
            finished: vec!["*".into()],
        }
    }

    pub fn wants(&self, ev: &BridgeEvent) -> bool {
        let rules = match ev.kind {
            EventKind::Blocked => &self.blocked,
            EventKind::Finished => &self.finished,
        };
        pane_matches(rules, &ev.pane)
    }
}

pub struct Bridge {
    machine: String,
    notify: NotifyRules,
    prev: Option<PaneMap>,
    throttle: Throttle,
    /// Unix seconds each pane was last seen entering `working`.
    turn_start: HashMap<String, u64>,
}

impl Bridge {
    pub fn new(machine: impl Into<String>, throttle: ThrottleConfig, notify: NotifyRules) -> Self {
        Self {
            machine: machine.into(),
            notify,
            prev: None,
            throttle: Throttle::new(throttle),
            turn_start: HashMap::new(),
        }
    }

    /// Process one poll without hook notes.
    #[cfg(test)]
    pub fn step(&mut self, panes: &[PaneSnapshot], now: Instant) -> Option<String> {
        self.step_with(panes, now, 0, &Notes::new())
    }

    /// Process one poll. The first call only records a baseline, so starting
    /// the daemon never floods the channel with the current state. `notes`
    /// (Claude Code hook notes, empty unless enabled) enrich the events.
    pub fn step_with(
        &mut self,
        panes: &[PaneSnapshot],
        now: Instant,
        now_unix: u64,
        notes: &Notes,
    ) -> Option<String> {
        self.track_turns(panes, now_unix);
        let prev = self.prev.replace(index(panes))?;
        let live: Vec<&str> = panes.iter().map(|p| p.pane_id.as_str()).collect();
        self.throttle.forget_except(&live);
        // Filter before throttling: muted transitions never use rate budget.
        let events = diff(&prev, panes)
            .into_iter()
            .filter(|ev| self.notify.wants(ev))
            .collect();
        let mut admitted = self.throttle.admit(events, now)?;
        let book = self.book(notes, now_unix);
        for ev in &mut admitted.events {
            ev.detail = book.for_event(ev);
        }
        Some(render_message(
            &self.machine,
            &admitted.events,
            admitted.suppressed,
        ))
    }

    /// Board details: the current Notification note of each blocked pane.
    pub fn board_details(
        &self,
        panes: &[PaneSnapshot],
        notes: &Notes,
        now_unix: u64,
    ) -> HashMap<String, String> {
        let book = self.book(notes, now_unix);
        panes
            .iter()
            .filter(|p| p.is_agent() && p.state == AgentState::Blocked)
            .filter_map(|p| {
                book.detail(&p.pane_id, HookKind::Notification)
                    .map(|d| (p.pane_id.clone(), d))
            })
            .collect()
    }

    fn book<'a>(&'a self, notes: &'a Notes, now_unix: u64) -> NoteBook<'a> {
        NoteBook {
            notes,
            turn_start: &self.turn_start,
            now: now_unix,
        }
    }

    /// Record when each pane starts a turn (enters `working`). The baseline
    /// poll records nothing: a pane already working has an unknown start.
    fn track_turns(&mut self, panes: &[PaneSnapshot], now_unix: u64) {
        if let Some(prev) = &self.prev {
            for p in panes.iter().filter(|p| p.state == AgentState::Working) {
                let was = prev.get(&p.pane_id).map(|q| q.state);
                if was != Some(AgentState::Working) {
                    self.turn_start.insert(p.pane_id.clone(), now_unix);
                }
            }
        }
        self.turn_start
            .retain(|id, _| panes.iter().any(|p| &p.pane_id == id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::AgentState;
    use std::time::Duration;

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

    #[test]
    fn first_poll_is_baseline_only() {
        let mut b = Bridge::new("box", ThrottleConfig::default(), NotifyRules::all());
        assert_eq!(
            b.step(&[pane("p1", AgentState::Blocked)], Instant::now()),
            None
        );
    }

    #[test]
    fn full_lifecycle() {
        let mut b = Bridge::new("box", ThrottleConfig::default(), NotifyRules::all());
        let t0 = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(b.step(&[pane("p1", AgentState::Idle)], t0), None);
        assert_eq!(b.step(&[pane("p1", AgentState::Working)], t0 + s(3)), None);
        let blocked = b
            .step(&[pane("p1", AgentState::Blocked)], t0 + s(6))
            .unwrap();
        assert!(blocked.contains("needs you"), "{blocked}");
        assert_eq!(b.step(&[pane("p1", AgentState::Working)], t0 + s(9)), None);
        let done = b.step(&[pane("p1", AgentState::Done)], t0 + s(12)).unwrap();
        assert!(done.contains("✅ **ws** finished"), "{done}");
        // Nothing changes -> nothing posted.
        assert_eq!(b.step(&[pane("p1", AgentState::Done)], t0 + s(15)), None);
    }

    fn stop_note(at: u64, text: &str) -> Notes {
        use crate::core::hooks::{HookKind, HookNote};
        Notes::from([(
            "p1".to_string(),
            HookNote {
                pane_id: "p1".into(),
                kind: HookKind::Stop,
                text: text.into(),
                at,
                id: None,
            },
        )])
    }

    #[test]
    fn finished_message_carries_this_turns_stop_note_only() {
        let mut b = Bridge::new("box", ThrottleConfig::default(), NotifyRules::all());
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let none = Notes::new();
        b.step_with(&[pane("p1", AgentState::Idle)], t0, 100, &none);
        b.step_with(&[pane("p1", AgentState::Working)], t0 + s(3), 103, &none);
        // A note from before this turn started is stale.
        let msg = b
            .step_with(
                &[pane("p1", AgentState::Done)],
                t0 + s(6),
                106,
                &stop_note(90, "old turn"),
            )
            .unwrap();
        assert!(!msg.contains("old turn"), "{msg}");
        b.step_with(&[pane("p1", AgentState::Working)], t0 + s(200), 300, &none);
        let msg = b
            .step_with(
                &[pane("p1", AgentState::Done)],
                t0 + s(400),
                500,
                &stop_note(499, "Shipped the fix"),
            )
            .unwrap();
        assert!(msg.contains("finished: “Shipped the fix”"), "{msg}");
    }

    #[test]
    fn board_details_only_for_blocked_panes() {
        use crate::core::hooks::{HookKind, HookNote};
        let mut b = Bridge::new("box", ThrottleConfig::default(), NotifyRules::all());
        let t0 = Instant::now();
        let mut notes = Notes::new();
        for id in ["p1", "p2"] {
            notes.insert(
                id.into(),
                HookNote {
                    pane_id: id.into(),
                    kind: HookKind::Notification,
                    text: "needs permission".into(),
                    at: 1000,
                    id: None,
                },
            );
        }
        let panes = [
            pane("p1", AgentState::Blocked),
            pane("p2", AgentState::Working),
        ];
        b.step_with(&panes, t0, 1000, &notes);
        let d = b.board_details(&panes, &notes, 1000);
        assert_eq!(d.len(), 1);
        assert_eq!(d["p1"], "needs permission");
    }

    #[test]
    fn pane_that_vanishes_and_returns_is_tracked_fresh() {
        let mut b = Bridge::new("box", ThrottleConfig::default(), NotifyRules::all());
        let t0 = Instant::now();
        b.step(&[pane("p1", AgentState::Working)], t0);
        b.step(&[pane("p1", AgentState::Blocked)], t0);
        b.step(&[], t0);
        // Re-appearing already blocked: reported again despite cooldown,
        // because the dedupe entry was forgotten with the pane.
        assert!(b.step(&[pane("p1", AgentState::Blocked)], t0).is_some());
    }

    #[test]
    fn notify_rules_mute_chat_but_not_state() {
        let notify = NotifyRules {
            blocked: vec!["*".into()],
            finished: vec!["ws/w1:p9".into()],
        };
        let mut b = Bridge::new("box", ThrottleConfig::default(), notify);
        let t = Instant::now();
        let s = Duration::from_secs(1);
        let both = |a: AgentState, c: AgentState| vec![pane("w1:p1", a), pane("w1:p9", c)];
        assert_eq!(
            b.step(&both(AgentState::Working, AgentState::Working), t),
            None
        );
        // p1 finishes: muted. p9 finishes: allowed.
        let msg = b
            .step(&both(AgentState::Done, AgentState::Done), t + s)
            .unwrap();
        assert!(msg.contains("w1:p9") && !msg.contains("w1:p1"), "{msg}");
        // Only muted transitions -> no message at all.
        assert_eq!(
            b.step(&both(AgentState::Working, AgentState::Done), t + 2 * s),
            None
        );
        assert_eq!(
            b.step(&both(AgentState::Idle, AgentState::Done), t + 3 * s),
            None
        );
        // Blocked always goes out.
        let msg = b
            .step(&both(AgentState::Blocked, AgentState::Done), t + 4 * s)
            .unwrap();
        assert!(msg.contains("w1:p1"), "{msg}");
    }
}
