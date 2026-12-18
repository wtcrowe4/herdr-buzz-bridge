//! Minimal Buzz relay client, modelled on upstream `examples/countdown-bot`:
//! raw WebSocket + NIP-42 auth, events built with `buzz-sdk`.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use nostr::{
    Alphabet, Event, EventBuilder, Filter, JsonUtil, Keys, Kind, RelayUrl, SingleLetterTag, Tag,
};
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

use super::{BuzzSink, CanvasHead, CanvasWrite};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
pub const BOT_NAME: &str = "herdr-bot";
const BOT_ABOUT: &str = "Posts herdr agent state (blocked / finished) for this machine.";
/// Simple herd-of-panes glyph; data URL so the profile needs no media upload.
const BOT_ICON_DATA_URL: &str = "data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 128 128'%3E%3Crect width='128' height='128' rx='28' fill='%23131622'/%3E%3Crect x='22' y='26' width='38' height='34' rx='6' fill='%2334d399'/%3E%3Crect x='68' y='26' width='38' height='34' rx='6' fill='%23facc15'/%3E%3Crect x='22' y='68' width='38' height='34' rx='6' fill='%23f87171'/%3E%3Crect x='68' y='68' width='38' height='34' rx='6' fill='%237dd3fc'/%3E%3C/svg%3E";

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

pub struct RelayClient {
    ws: Ws,
    keys: Keys,
    channel: Uuid,
    sub_counter: u64,
    /// Live channel subscription for inbound commands, when open.
    inbound_open: bool,
    /// Channel messages from the live subscription, not yet handled. Filled
    /// by every read path, so request/response reads never drop them.
    inbox: VecDeque<Event>,
}

/// Subscription id of the live inbound subscription.
const INBOUND_SUB: &str = "herdr-buzz-inbound";
/// Inbox cap; beyond this the oldest unhandled messages are dropped.
const INBOX_CAP: usize = 200;

/// Outcome of the channel-membership check.
#[derive(Debug, PartialEq, Eq)]
pub enum Membership {
    Member {
        role: Option<String>,
    },
    NotMember,
    /// Relay returned no member list for the channel (old relay, or no access).
    Unknown,
}

impl RelayClient {
    /// Open the WebSocket and complete NIP-42 auth as the bot key.
    pub async fn connect(relay_url: &str, keys: Keys, channel: Uuid) -> Result<Self> {
        let relay = RelayUrl::parse(relay_url).context("invalid relay URL")?;
        let (ws, _) = tokio::time::timeout(REPLY_TIMEOUT, connect_async(relay_url))
            .await
            .context("timed out connecting to relay")?
            .context("WebSocket connect failed")?;
        let mut client = Self {
            ws,
            keys,
            channel,
            sub_counter: 0,
            inbound_open: false,
            inbox: VecDeque::new(),
        };

        let challenge = client.wait_for_auth_challenge().await?;
        let auth = EventBuilder::auth(challenge, relay).sign_with_keys(&client.keys)?;
        let auth_id = auth.id.to_hex();
        client.send(json!(["AUTH", auth])).await?;
        client
            .wait_for_ok(&auth_id)
            .await?
            .map_err(|reason| anyhow!("relay rejected event: {reason}"))
            .context("relay rejected NIP-42 auth (is the bot pubkey on the relay roster?)")?;
        Ok(client)
    }

    pub fn public_key(&self) -> nostr::PublicKey {
        self.keys.public_key()
    }

    /// Publish the kind:0 profile so the bot shows up with a name and icon.
    pub async fn publish_profile(&mut self, display_name: &str) -> Result<()> {
        let event = buzz_sdk::builders::build_profile(
            Some(display_name),
            Some(BOT_NAME),
            Some(BOT_ICON_DATA_URL),
            Some(BOT_ABOUT),
            None,
        )?
        .sign_with_keys(&self.keys)?;
        self.publish(event).await.context("publishing profile")
    }

    /// NIP-29 kind:9000 self-add with `role=bot`. Open channels accept it;
    /// private channels need an admin to add the bot instead.
    pub async fn announce_membership(&mut self) -> Result<()> {
        // nostr 0.44 drops a `p` tag naming the signer unless self-tagging is
        // allowed; the relay then rejects the add as "missing p tag".
        let event = EventBuilder::new(Kind::Custom(9000), "")
            .allow_self_tagging()
            .tags([
                Tag::parse(["h", &self.channel.to_string()])?,
                Tag::parse(["p", &self.keys.public_key().to_hex()])?,
                Tag::parse(["role", "bot"])?,
            ])
            .sign_with_keys(&self.keys)?;
        self.publish(event)
            .await
            .context("channel self-add (kind 9000)")
    }

    /// Read the channel's kind:39002 member list and look for the bot.
    pub async fn channel_membership(&mut self) -> Result<Membership> {
        let filter = Filter::new()
            .kind(Kind::Custom(39002))
            .custom_tag(
                SingleLetterTag::lowercase(Alphabet::D),
                self.channel.to_string(),
            )
            .limit(1);
        let events = self.fetch(filter).await?;
        let me = self.keys.public_key().to_hex();
        Ok(events
            .iter()
            .max_by_key(|e| e.created_at)
            .map(|e| member_role(e, &me))
            .unwrap_or(Membership::Unknown))
    }

    /// Open the live subscription for channel messages (kind 9) from `since`
    /// on. Events land in the inbox; take them with [`Self::take_inbound`].
    pub async fn subscribe_inbound(&mut self, since: u64) -> Result<()> {
        let filter = json!({
            "kinds": [9],
            "#h": [self.channel.to_string()],
            "since": since,
        });
        self.send(json!(["REQ", INBOUND_SUB, filter])).await?;
        self.inbound_open = true;
        Ok(())
    }

    /// Is the inbound subscription open (not closed by the relay)?
    pub fn inbound_open(&self) -> bool {
        self.inbound_open
    }

    #[cfg(test)]
    pub fn inbox_len(&self) -> usize {
        self.inbox.len()
    }

    /// Channel messages received since the last call, oldest first.
    pub fn take_inbound(&mut self) -> Vec<Event> {
        self.inbox.drain(..).collect()
    }

    /// Reply in the thread of `to`, mentioning its author.
    pub async fn reply(&mut self, to: &Event, text: &str) -> Result<()> {
        let thread = buzz_sdk::ThreadRef {
            root_event_id: thread_root(to).unwrap_or(to.id),
            parent_event_id: to.id,
        };
        let author = to.pubkey.to_hex();
        let event = buzz_sdk::builders::build_message(
            self.channel,
            text,
            Some(&thread),
            &[author.as_str()],
            false,
            &[],
            &[],
        )?
        .sign_with_keys(&self.keys)?;
        self.publish(event).await.context("posting reply")
    }

    /// Process one incoming frame (answers pings, surfaces closes, queues
    /// inbound messages). Call this in the idle loop so the connection's
    /// liveness is noticed promptly.
    pub async fn pump(&mut self) -> Result<()> {
        let msg = self
            .ws
            .next()
            .await
            .ok_or_else(|| anyhow!("relay closed the WebSocket"))??;
        match msg {
            Message::Ping(bytes) => self.ws.send(Message::Pong(bytes)).await?,
            Message::Close(frame) => bail!("relay closed connection: {frame:?}"),
            Message::Text(text) => {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if !self.route_inbound(&v) {
                        log_unsolicited(&v);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Frames for the live inbound subscription: queue events, note a close.
    /// Returns `true` when the frame was consumed.
    fn route_inbound(&mut self, v: &Value) -> bool {
        if v.get(1).and_then(Value::as_str) != Some(INBOUND_SUB) {
            return false;
        }
        match v.get(0).and_then(Value::as_str) {
            Some("EVENT") => {
                let parsed = v.get(2).map(|raw| Event::from_json(raw.to_string()));
                match parsed {
                    Some(Ok(ev)) => {
                        if self.inbox.len() >= INBOX_CAP {
                            self.inbox.pop_front();
                            eprintln!("inbound: backlog full; dropped oldest message");
                        }
                        self.inbox.push_back(ev);
                    }
                    _ => eprintln!("inbound: unparseable event skipped"),
                }
                true
            }
            Some("EOSE") => true,
            Some("CLOSED") => {
                eprintln!(
                    "inbound: relay closed the subscription: {}",
                    v.get(2).and_then(Value::as_str).unwrap_or("no reason")
                );
                self.inbound_open = false;
                true
            }
            _ => false,
        }
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn publish(&mut self, event: Event) -> Result<()> {
        self.publish_checked(event)
            .await?
            .map_err(|reason| anyhow!("relay rejected event: {reason}"))
    }

    /// Send an event; outer error = transport, inner = the relay's OK=false reason.
    async fn publish_checked(&mut self, event: Event) -> Result<std::result::Result<(), String>> {
        let id = event.id.to_hex();
        self.send(json!(["EVENT", event])).await?;
        self.wait_for_ok(&id).await
    }

    async fn fetch(&mut self, filter: Filter) -> Result<Vec<Event>> {
        self.fetch_raw(serde_json::to_value(filter)?).await
    }

    async fn fetch_raw(&mut self, filter: Value) -> Result<Vec<Event>> {
        self.sub_counter += 1;
        let sub = format!("herdr-buzz-{}", self.sub_counter);
        self.send(json!(["REQ", sub, filter])).await?;
        let mut events = Vec::new();
        loop {
            let v = self.next_json().await?;
            if v.get(1).and_then(Value::as_str) != Some(sub.as_str()) {
                continue;
            }
            match v.get(0).and_then(Value::as_str) {
                Some("EVENT") => {
                    let raw = v.get(2).ok_or_else(|| anyhow!("EVENT without payload"))?;
                    events.push(Event::from_json(raw.to_string())?);
                }
                Some("EOSE") => break,
                Some("CLOSED") => bail!(
                    "relay closed subscription: {}",
                    v.get(2).and_then(Value::as_str).unwrap_or("no reason")
                ),
                _ => {}
            }
        }
        let _ = self.send(json!(["CLOSE", sub])).await;
        Ok(events)
    }

    async fn wait_for_auth_challenge(&mut self) -> Result<String> {
        loop {
            let v = self.next_json().await?;
            if v.get(0).and_then(Value::as_str) == Some("AUTH") {
                return v
                    .get(1)
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .ok_or_else(|| anyhow!("AUTH message missing challenge"));
            }
        }
    }

    async fn wait_for_ok(&mut self, event_id: &str) -> Result<std::result::Result<(), String>> {
        loop {
            let v = self.next_json().await?;
            match parse_ok(&v, event_id) {
                Some(r) => return Ok(r),
                None => {
                    if v.get(0).and_then(Value::as_str) == Some("NOTICE") {
                        eprintln!("relay notice: {v}");
                    }
                }
            }
        }
    }

    async fn next_json(&mut self) -> Result<Value> {
        loop {
            let msg = tokio::time::timeout(REPLY_TIMEOUT, self.ws.next())
                .await
                .context("timed out waiting for relay")?
                .ok_or_else(|| anyhow!("relay closed the WebSocket"))??;
            match msg {
                Message::Text(text) => {
                    let v: Value = serde_json::from_str(&text)?;
                    if !self.route_inbound(&v) {
                        return Ok(v);
                    }
                }
                Message::Ping(bytes) => self.ws.send(Message::Pong(bytes)).await?,
                Message::Close(frame) => bail!("relay closed connection: {frame:?}"),
                _ => {}
            }
        }
    }

    async fn send(&mut self, v: Value) -> Result<()> {
        self.ws.send(Message::Text(v.to_string().into())).await?;
        Ok(())
    }
}

impl BuzzSink for RelayClient {
    async fn post_message(&mut self, text: &str) -> Result<()> {
        let event =
            buzz_sdk::builders::build_message(self.channel, text, None, &[], false, &[], &[])?
                .sign_with_keys(&self.keys)?;
        self.publish(event).await.context("posting message")
    }

    async fn get_canvas(&mut self) -> Result<Option<CanvasHead>> {
        // The relay orders `created_at DESC, id ASC`, so limit 1 is the head.
        // This read gates a write, so pin it to the writer pool like Buzz's
        // own CLI does (`consistency: strong`); replicas could lag.
        let filter = json!({
            "kinds": [KIND_CANVAS],
            "#h": [self.channel.to_string()],
            "limit": 1,
            "consistency": "strong",
        });
        let events = self.fetch_raw(filter).await.context("reading canvas")?;
        Ok(canvas_head(&events))
    }

    async fn put_canvas(
        &mut self,
        content: &str,
        base: Option<&CanvasHead>,
    ) -> Result<CanvasWrite> {
        let builder = match base {
            Some(h) => buzz_sdk::builders::build_set_canvas_after_head(
                self.channel,
                content,
                &h.id,
                h.created_at,
            )?,
            None => buzz_sdk::builders::build_set_canvas(self.channel, content, Some("none"))?,
        };
        let event = builder.sign_with_keys(&self.keys)?;
        match self
            .publish_checked(event)
            .await
            .context("writing canvas")?
        {
            Ok(()) => Ok(CanvasWrite::Written),
            Err(reason) if reason.starts_with("conflict:") => Ok(CanvasWrite::Conflict(reason)),
            Err(reason) => bail!("relay rejected event: {reason}"),
        }
    }
}

const KIND_CANVAS: u16 = 40100;

/// The live head among canvas events: newest `created_at`, ties to the
/// smallest id (the relay's `created_at DESC, id ASC` read order).
fn canvas_head(events: &[Event]) -> Option<CanvasHead> {
    events
        .iter()
        .filter(|e| e.kind == Kind::Custom(KIND_CANVAS))
        .min_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.to_hex().cmp(&b.id.to_hex()))
        })
        .map(|e| CanvasHead {
            id: e.id.to_hex(),
            created_at: e.created_at.as_secs(),
            content: e.content.clone(),
        })
}

/// `["OK", id, accepted, reason]` for our event id -> `Some(result)`.
fn parse_ok(v: &Value, event_id: &str) -> Option<std::result::Result<(), String>> {
    if v.get(0).and_then(Value::as_str) != Some("OK")
        || v.get(1).and_then(Value::as_str) != Some(event_id)
    {
        return None;
    }
    if v.get(2).and_then(Value::as_bool) == Some(true) {
        Some(Ok(()))
    } else {
        Some(Err(v
            .get(3)
            .and_then(Value::as_str)
            .unwrap_or("unknown reason")
            .to_string()))
    }
}

/// Find `pubkey_hex` among a kind:39002 list's `p` tags.
fn member_role(event: &Event, pubkey_hex: &str) -> Membership {
    event
        .tags
        .iter()
        .map(|t| t.as_slice())
        .find(|p| {
            p.first().map(String::as_str) == Some("p")
                && p.get(1).map(String::as_str) == Some(pubkey_hex)
        })
        .map(|p| Membership::Member {
            role: p.get(3).filter(|r| !r.is_empty()).cloned(),
        })
        .unwrap_or(Membership::NotMember)
}

fn log_unsolicited(v: &Value) {
    if matches!(v.get(0).and_then(Value::as_str), Some("NOTICE" | "CLOSED")) {
        eprintln!("relay: {v}");
    }
}

/// Thread root of a channel message: its `e … root` tag, else its `e … reply`
/// tag (a direct reply's parent is the root). `None` for a top-level message.
fn thread_root(ev: &Event) -> Option<nostr::EventId> {
    let e_tag = |marker: &str| {
        ev.tags.iter().map(|t| t.as_slice()).find_map(|t| {
            (t.first().map(String::as_str) == Some("e")
                && t.get(3).map(String::as_str) == Some(marker))
            .then(|| t.get(1).and_then(|id| nostr::EventId::from_hex(id).ok()))
            .flatten()
        })
    };
    e_tag("root").or_else(|| e_tag("reply"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn ok_parsing() {
        assert_eq!(
            parse_ok(&json!(["OK", "abc", true, ""]), "abc"),
            Some(Ok(()))
        );
        assert_eq!(
            parse_ok(
                &json!(["OK", "abc", false, "restricted: not a member"]),
                "abc"
            ),
            Some(Err("restricted: not a member".into()))
        );
        assert_eq!(parse_ok(&json!(["OK", "other", true, ""]), "abc"), None);
        assert_eq!(parse_ok(&json!(["NOTICE", "hi"]), "abc"), None);
    }

    #[test]
    fn member_list_lookup() {
        let author = Keys::generate();
        let bot = Keys::generate().public_key().to_hex();
        let other = Keys::generate().public_key().to_hex();
        let event = EventBuilder::new(Kind::Custom(39002), "")
            .tags([
                Tag::parse(["d", "00000000-0000-0000-0000-000000000001"]).unwrap(),
                Tag::parse(["p", other.as_str(), "", "member"]).unwrap(),
                Tag::parse(["p", bot.as_str(), "", "bot"]).unwrap(),
            ])
            .sign_with_keys(&author)
            .unwrap();
        assert_eq!(
            member_role(&event, &bot),
            Membership::Member {
                role: Some("bot".into())
            }
        );
        let stranger = Keys::generate().public_key().to_hex();
        assert_eq!(member_role(&event, &stranger), Membership::NotMember);
    }

    /// Minimal fake relay: AUTH challenge, OK for every EVENT (unless its kind
    /// is in `reject`), EOSE for every REQ. Canvas (40100) writes are CAS-checked
    /// against `expected-revision` and the head is served to canvas REQs.
    /// Returns the events it received.
    async fn fake_relay(reject: &'static [u16]) -> (String, tokio::task::JoinHandle<Vec<Event>>) {
        fake_relay_with(reject, Vec::new()).await
    }

    /// Like [`fake_relay`]; `inbound` events are delivered on the live
    /// inbound subscription as soon as it is opened.
    pub(crate) async fn fake_relay_with(
        reject: &'static [u16],
        inbound: Vec<Event>,
    ) -> (String, tokio::task::JoinHandle<Vec<Event>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            ws.send(Message::Text(
                json!(["AUTH", "challenge-1"]).to_string().into(),
            ))
            .await
            .unwrap();
            let mut seen = Vec::new();
            let mut canvas: Option<Event> = None;
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                let v: Value = serde_json::from_str(&text).unwrap();
                match v[0].as_str() {
                    Some("EVENT") | Some("AUTH") => {
                        let ev = Event::from_json(v[1].to_string()).unwrap();
                        ev.verify().unwrap();
                        // NIP-42: auth events travel as AUTH, never as EVENT.
                        assert_eq!(v[0] == "AUTH", ev.kind == Kind::Authentication);
                        let mut ok = !reject.contains(&ev.kind.as_u16());
                        let mut reason = if ok { "" } else { "blocked: nope" };
                        if ok && ev.kind.as_u16() == KIND_CANVAS {
                            let expected = ev
                                .tags
                                .iter()
                                .map(|t| t.as_slice())
                                .find(|t| t[0] == "expected-revision")
                                .map(|t| t[1].clone());
                            let head = canvas
                                .as_ref()
                                .map(|h| h.id.to_hex())
                                .unwrap_or_else(|| "none".into());
                            if expected.is_some_and(|e| e != head) {
                                ok = false;
                                reason = "conflict: canvas changed since it was loaded";
                            } else {
                                canvas = Some(ev.clone());
                            }
                        }
                        let reply = json!(["OK", ev.id.to_hex(), ok, reason]);
                        seen.push(ev);
                        ws.send(Message::Text(reply.to_string().into()))
                            .await
                            .unwrap();
                    }
                    Some("REQ") if v[1] == INBOUND_SUB => {
                        assert_eq!(v[2]["kinds"], json!([9]));
                        for ev in &inbound {
                            let frame = json!(["EVENT", INBOUND_SUB, ev]);
                            ws.send(Message::Text(frame.to_string().into()))
                                .await
                                .unwrap();
                        }
                        let eose = json!(["EOSE", INBOUND_SUB]);
                        ws.send(Message::Text(eose.to_string().into()))
                            .await
                            .unwrap();
                    }
                    Some("REQ") => {
                        let wants_canvas = v[2]["kinds"]
                            .as_array()
                            .is_some_and(|k| k.contains(&json!(KIND_CANVAS)));
                        if let (true, Some(head)) = (wants_canvas, canvas.as_ref()) {
                            let ev = json!(["EVENT", v[1], head]);
                            ws.send(Message::Text(ev.to_string().into())).await.unwrap();
                        }
                        let eose = json!(["EOSE", v[1]]);
                        ws.send(Message::Text(eose.to_string().into()))
                            .await
                            .unwrap();
                    }
                    _ => {}
                }
            }
            seen
        });
        (url, handle)
    }

    #[tokio::test]
    async fn end_to_end_against_fake_relay() {
        let (url, relay) = fake_relay(&[]).await;
        let keys = Keys::generate();
        let channel = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let mut c = RelayClient::connect(&url, keys.clone(), channel)
            .await
            .unwrap();
        c.publish_profile("Herdr Bot").await.unwrap();
        c.announce_membership().await.unwrap();
        c.post_message("hello **channel**").await.unwrap();
        assert_eq!(c.channel_membership().await.unwrap(), Membership::Unknown);
        c.close().await;

        let seen = relay.await.unwrap();
        let kinds: Vec<u16> = seen.iter().map(|e| e.kind.as_u16()).collect();
        assert_eq!(kinds, vec![22242, 0, 9000, 9]);
        assert!(seen.iter().all(|e| e.pubkey == keys.public_key()));
        let tag = |e: &Event, name: &str| {
            e.tags
                .iter()
                .map(|t| t.as_slice().to_vec())
                .find(|t| t[0] == name)
                .map(|t| t[1].clone())
        };
        assert_eq!(tag(&seen[0], "challenge").as_deref(), Some("challenge-1"));
        assert!(seen[1].content.contains("Herdr Bot"));
        assert_eq!(tag(&seen[2], "role").as_deref(), Some("bot"));
        assert_eq!(
            tag(&seen[2], "p").as_deref(),
            Some(keys.public_key().to_hex().as_str())
        );
        assert_eq!(
            tag(&seen[3], "h").as_deref(),
            Some(channel.to_string().as_str())
        );
        assert_eq!(seen[3].content, "hello **channel**");
    }

    #[tokio::test]
    async fn canvas_read_and_compare_and_swap() {
        let (url, relay) = fake_relay(&[]).await;
        let channel = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let mut c = RelayClient::connect(&url, Keys::generate(), channel)
            .await
            .unwrap();

        assert_eq!(c.get_canvas().await.unwrap(), None);
        assert_eq!(
            c.put_canvas("# Notes", None).await.unwrap(),
            CanvasWrite::Written
        );
        let head = c.get_canvas().await.unwrap().unwrap();
        assert_eq!(head.content, "# Notes");

        // Stale precondition ("no canvas yet") -> conflict, not an error.
        assert!(matches!(
            c.put_canvas("# Clobber", None).await.unwrap(),
            CanvasWrite::Conflict(r) if r.starts_with("conflict:")
        ));
        assert_eq!(c.get_canvas().await.unwrap().unwrap().content, "# Notes");

        // The daemon path: read, splice, CAS write.
        let out = crate::buzz::sync_canvas_section(&mut c, "box", "TABLE")
            .await
            .unwrap();
        assert_eq!(out, crate::buzz::SyncOutcome::Written);
        let now = c.get_canvas().await.unwrap().unwrap();
        assert!(now
            .content
            .starts_with("# Notes\n\n<!-- herdr-buzz:begin box -->"));
        assert!(now.created_at > head.created_at || now.id != head.id);
        c.close().await;

        let seen = relay.await.unwrap();
        let writes: Vec<&Event> = seen
            .iter()
            .filter(|e| e.kind.as_u16() == KIND_CANVAS)
            .collect();
        assert_eq!(writes.len(), 3);
        let expected = |e: &Event| {
            e.tags
                .iter()
                .map(|t| t.as_slice().to_vec())
                .find(|t| t[0] == "expected-revision")
                .map(|t| t[1].clone())
        };
        assert_eq!(expected(writes[0]).as_deref(), Some("none"));
        assert_eq!(expected(writes[2]), Some(head.id));
        assert!(writes.iter().all(|e| e
            .tags
            .iter()
            .any(|t| t.as_slice() == ["h", channel.to_string().as_str()])));
    }

    #[test]
    fn canvas_head_picks_newest_then_smallest_id() {
        let keys = Keys::generate();
        let mk = |content: &str, ts: u64| {
            EventBuilder::new(Kind::Custom(KIND_CANVAS), content)
                .custom_created_at(nostr::Timestamp::from(ts))
                .sign_with_keys(&keys)
                .unwrap()
        };
        let old = mk("old", 100);
        let a = mk("a", 200);
        let b = mk("b", 200);
        let smaller = if a.id.to_hex() < b.id.to_hex() {
            "a"
        } else {
            "b"
        };
        let head = canvas_head(&[old, a, b]).unwrap();
        assert_eq!(head.content, smaller);
        assert_eq!(head.created_at, 200);
        assert_eq!(canvas_head(&[]), None);
    }

    #[tokio::test]
    async fn inbound_messages_survive_interleaved_reads_and_get_threaded_replies() {
        let channel = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let owner = Keys::generate();
        let root = EventBuilder::new(Kind::Custom(9), "root")
            .sign_with_keys(&owner)
            .unwrap();
        let top = buzz_sdk::builders::build_message(
            channel,
            "@Herdr Bot rig status",
            None,
            &[],
            false,
            &[],
            &[],
        )
        .unwrap()
        .sign_with_keys(&owner)
        .unwrap();
        let in_thread = buzz_sdk::builders::build_message(
            channel,
            "@Herdr Bot rig board",
            Some(&buzz_sdk::ThreadRef {
                root_event_id: root.id,
                parent_event_id: root.id,
            }),
            &[],
            false,
            &[],
            &[],
        )
        .unwrap()
        .sign_with_keys(&owner)
        .unwrap();
        let (url, relay) = fake_relay_with(&[], vec![top.clone(), in_thread.clone()]).await;
        let mut c = RelayClient::connect(&url, Keys::generate(), channel)
            .await
            .unwrap();
        c.subscribe_inbound(1_000).await.unwrap();
        assert!(c.inbound_open());
        // A request/response read while inbound frames arrive: none are lost.
        assert_eq!(c.get_canvas().await.unwrap(), None);
        let got = c.take_inbound();
        assert_eq!(
            got.iter().map(|e| e.id).collect::<Vec<_>>(),
            vec![top.id, in_thread.id]
        );
        assert!(c.take_inbound().is_empty());

        c.reply(&got[0], "ok top").await.unwrap();
        c.reply(&got[1], "ok thread").await.unwrap();
        c.close().await;

        let seen = relay.await.unwrap();
        let replies: Vec<&Event> = seen.iter().filter(|e| e.kind.as_u16() == 9).collect();
        let tags = |e: &Event| -> Vec<Vec<String>> {
            e.tags.iter().map(|t| t.as_slice().to_vec()).collect()
        };
        let owner_hex = owner.public_key().to_hex();
        let top_hex = top.id.to_hex();
        let root_hex = root.id.to_hex();
        let thread_hex = in_thread.id.to_hex();
        // Top-level command: the reply threads under it.
        let t0 = tags(replies[0]);
        assert!(t0.contains(&vec![
            "e".into(),
            top_hex.clone(),
            "".into(),
            "reply".into()
        ]));
        assert!(t0.contains(&vec!["p".into(), owner_hex.clone()]));
        // Command inside a thread: the reply stays in that thread.
        let t1 = tags(replies[1]);
        assert!(t1.contains(&vec!["e".into(), root_hex, "".into(), "root".into()]));
        assert!(t1.contains(&vec!["e".into(), thread_hex, "".into(), "reply".into()]));
        assert!(t1.contains(&vec!["p".into(), owner_hex]));
    }

    #[tokio::test]
    async fn rejected_post_is_an_error() {
        let (url, relay) = fake_relay(&[9]).await;
        let channel = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let mut c = RelayClient::connect(&url, Keys::generate(), channel)
            .await
            .unwrap();
        let err = c.post_message("x").await.unwrap_err();
        assert!(format!("{err:#}").contains("relay rejected event: blocked: nope"));
        c.close().await;
        relay.await.unwrap();
    }

    #[tokio::test]
    async fn rejected_auth_is_an_error() {
        let (url, relay) = fake_relay(&[22242]).await;
        let channel = Uuid::parse_str("00000000-0000-0000-0000-000000000001").unwrap();
        let err = RelayClient::connect(&url, Keys::generate(), channel)
            .await
            .err()
            .unwrap();
        assert!(format!("{err:#}").contains("relay roster"));
        relay.abort();
    }
}
