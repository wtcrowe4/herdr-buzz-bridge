//! The daemon's brain: feed it snapshots, get back messages to post.

use std::time::Instant;

use super::board::render_message;
use super::diff::{diff, index, PaneMap};
use super::model::PaneSnapshot;
use super::throttle::{Throttle, ThrottleConfig};

pub struct Bridge {
    machine: String,
    prev: Option<PaneMap>,
    throttle: Throttle,
}

impl Bridge {
    pub fn new(machine: impl Into<String>, throttle: ThrottleConfig) -> Self {
        Self {
            machine: machine.into(),
            prev: None,
            throttle: Throttle::new(throttle),
        }
    }

    /// Process one poll. The first call only records a baseline, so starting
    /// the daemon never floods the channel with the current state.
    pub fn step(&mut self, panes: &[PaneSnapshot], now: Instant) -> Option<String> {
        let prev = self.prev.replace(index(panes))?;
        let live: Vec<&str> = panes.iter().map(|p| p.pane_id.as_str()).collect();
        self.throttle.forget_except(&live);
        let admitted = self.throttle.admit(diff(&prev, panes), now)?;
        Some(render_message(
            &self.machine,
            &admitted.events,
            admitted.suppressed,
        ))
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
        let mut b = Bridge::new("box", ThrottleConfig::default());
        assert_eq!(
            b.step(&[pane("p1", AgentState::Blocked)], Instant::now()),
            None
        );
    }

    #[test]
    fn full_lifecycle() {
        let mut b = Bridge::new("box", ThrottleConfig::default());
        let t0 = Instant::now();
        let s = Duration::from_secs;
        assert_eq!(b.step(&[pane("p1", AgentState::Idle)], t0), None);
        assert_eq!(b.step(&[pane("p1", AgentState::Working)], t0 + s(3)), None);
        let blocked = b
            .step(&[pane("p1", AgentState::Blocked)], t0 + s(6))
            .unwrap();
        assert!(blocked.contains("blocked"), "{blocked}");
        assert_eq!(b.step(&[pane("p1", AgentState::Working)], t0 + s(9)), None);
        let done = b.step(&[pane("p1", AgentState::Done)], t0 + s(12)).unwrap();
        assert!(done.contains("finished (done)"), "{done}");
        // Nothing changes -> nothing posted.
        assert_eq!(b.step(&[pane("p1", AgentState::Done)], t0 + s(15)), None);
    }

    #[test]
    fn pane_that_vanishes_and_returns_is_tracked_fresh() {
        let mut b = Bridge::new("box", ThrottleConfig::default());
        let t0 = Instant::now();
        b.step(&[pane("p1", AgentState::Working)], t0);
        b.step(&[pane("p1", AgentState::Blocked)], t0);
        b.step(&[], t0);
        // Re-appearing already blocked: reported again despite cooldown,
        // because the dedupe entry was forgotten with the pane.
        assert!(b.step(&[pane("p1", AgentState::Blocked)], t0).is_some());
    }
}
