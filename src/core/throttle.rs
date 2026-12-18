//! Dedupe and rate-limit outgoing messages so a flapping agent cannot spam
//! the channel. Pure: callers pass the current time in.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::model::{BridgeEvent, EventKind};

#[derive(Debug, Clone, Copy)]
pub struct ThrottleConfig {
    /// Identical (pane, kind) events inside this window are dropped.
    pub cooldown: Duration,
    /// At most this many messages per `window`.
    pub max_messages: usize,
    pub window: Duration,
}

impl Default for ThrottleConfig {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(60),
            max_messages: 6,
            window: Duration::from_secs(60),
        }
    }
}

#[derive(Debug)]
pub struct Throttle {
    cfg: ThrottleConfig,
    last_seen: HashMap<(String, EventKind), Instant>,
    sent: VecDeque<Instant>,
    suppressed: usize,
}

/// Result of [`Throttle::admit`].
#[derive(Debug, PartialEq, Eq)]
pub struct Admitted {
    /// Events to put in the next message (may be empty).
    pub events: Vec<BridgeEvent>,
    /// Events dropped by the rate limit since the last message that went out.
    /// Report this so the channel knows it missed something.
    pub suppressed: usize,
}

impl Throttle {
    pub fn new(cfg: ThrottleConfig) -> Self {
        Self {
            cfg,
            last_seen: HashMap::new(),
            sent: VecDeque::new(),
            suppressed: 0,
        }
    }

    /// Filter one poll's events. Returns `None` when nothing should be sent.
    /// One call == at most one outgoing message.
    pub fn admit(&mut self, events: Vec<BridgeEvent>, now: Instant) -> Option<Admitted> {
        let cooldown = self.cfg.cooldown;
        let fresh: Vec<BridgeEvent> = events
            .into_iter()
            .filter(|ev| {
                let key = (ev.pane.pane_id.clone(), ev.kind);
                let dup = self
                    .last_seen
                    .get(&key)
                    .is_some_and(|t| now.duration_since(*t) < cooldown);
                // Refresh on every sighting: a flapping pane stays quiet until it settles.
                self.last_seen.insert(key, now);
                !dup
            })
            .collect();

        if fresh.is_empty() {
            return None;
        }

        while self
            .sent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= self.cfg.window)
        {
            self.sent.pop_front();
        }

        if self.sent.len() >= self.cfg.max_messages {
            self.suppressed += fresh.len();
            return None;
        }

        self.sent.push_back(now);
        Some(Admitted {
            events: fresh,
            suppressed: std::mem::take(&mut self.suppressed),
        })
    }

    /// Drop dedupe entries for panes that no longer exist.
    pub fn forget_except(&mut self, live_pane_ids: &[&str]) {
        self.last_seen
            .retain(|(id, _), _| live_pane_ids.contains(&id.as_str()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{AgentState, PaneSnapshot};

    fn ev(id: &str, kind: EventKind) -> BridgeEvent {
        BridgeEvent {
            kind,
            from: Some(AgentState::Working),
            pane: PaneSnapshot {
                pane_id: id.into(),
                workspace_id: "w1".into(),
                workspace_label: None,
                workspace_number: None,
                pane_label: None,
                agent: Some("claude".into()),
                state: AgentState::Blocked,
                title: None,
            },
            detail: None,
        }
    }

    fn cfg(max: usize) -> ThrottleConfig {
        ThrottleConfig {
            cooldown: Duration::from_secs(60),
            max_messages: max,
            window: Duration::from_secs(60),
        }
    }

    #[test]
    fn empty_input_sends_nothing() {
        let mut t = Throttle::new(cfg(5));
        assert!(t.admit(vec![], Instant::now()).is_none());
    }

    #[test]
    fn duplicate_within_cooldown_is_dropped() {
        let mut t = Throttle::new(cfg(5));
        let t0 = Instant::now();
        assert!(t.admit(vec![ev("p1", EventKind::Blocked)], t0).is_some());
        assert!(t
            .admit(
                vec![ev("p1", EventKind::Blocked)],
                t0 + Duration::from_secs(10)
            )
            .is_none());
    }

    #[test]
    fn duplicate_after_cooldown_is_sent() {
        let mut t = Throttle::new(cfg(5));
        let t0 = Instant::now();
        t.admit(vec![ev("p1", EventKind::Blocked)], t0);
        assert!(t
            .admit(
                vec![ev("p1", EventKind::Blocked)],
                t0 + Duration::from_secs(61)
            )
            .is_some());
    }

    #[test]
    fn flapping_pane_stays_quiet_until_it_settles() {
        let mut t = Throttle::new(cfg(50));
        let t0 = Instant::now();
        t.admit(vec![ev("p1", EventKind::Blocked)], t0);
        // Sighted every 30s: each sighting refreshes the cooldown.
        for i in 1..=5 {
            assert!(t
                .admit(
                    vec![ev("p1", EventKind::Blocked)],
                    t0 + Duration::from_secs(30 * i)
                )
                .is_none());
        }
    }

    #[test]
    fn different_kind_or_pane_is_not_a_duplicate() {
        let mut t = Throttle::new(cfg(5));
        let t0 = Instant::now();
        t.admit(vec![ev("p1", EventKind::Blocked)], t0);
        let got = t
            .admit(
                vec![ev("p1", EventKind::Finished), ev("p2", EventKind::Blocked)],
                t0,
            )
            .unwrap();
        assert_eq!(got.events.len(), 2);
    }

    #[test]
    fn rate_limit_counts_suppressed_and_reports_once() {
        let mut t = Throttle::new(cfg(2));
        let t0 = Instant::now();
        assert!(t.admit(vec![ev("a", EventKind::Blocked)], t0).is_some());
        assert!(t.admit(vec![ev("b", EventKind::Blocked)], t0).is_some());
        assert!(t
            .admit(
                vec![ev("c", EventKind::Blocked), ev("d", EventKind::Blocked)],
                t0
            )
            .is_none());
        let next = t
            .admit(
                vec![ev("e", EventKind::Blocked)],
                t0 + Duration::from_secs(61),
            )
            .unwrap();
        assert_eq!(next.suppressed, 2);
        let after = t
            .admit(
                vec![ev("f", EventKind::Blocked)],
                t0 + Duration::from_secs(62),
            )
            .unwrap();
        assert_eq!(after.suppressed, 0);
    }

    #[test]
    fn forget_except_drops_dead_panes() {
        let mut t = Throttle::new(cfg(5));
        let t0 = Instant::now();
        t.admit(vec![ev("p1", EventKind::Blocked)], t0);
        t.forget_except(&[]);
        assert!(t.admit(vec![ev("p1", EventKind::Blocked)], t0).is_some());
    }
}
