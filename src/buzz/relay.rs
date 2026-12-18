//! Minimal Buzz relay client, modelled on upstream `examples/countdown-bot`:
//! raw WebSocket + NIP-42 auth, events built with `buzz-sdk`.

use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use nostr::{
    Alphabet, Event, EventBuilder, Filter, JsonUtil, Keys, Kind, RelayUrl, SingleLetterTag, Tag,
};
use serde_json::{json, Value};
use tokio_tungstenite::{connect_async, tungstenite::Message};
use uuid::Uuid;

use super::BuzzSink;

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const BOT_NAME: &str = "herdr-bot";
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
}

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
        };

        let challenge = client.wait_for_auth_challenge().await?;
        let auth = EventBuilder::auth(challenge, relay).sign_with_keys(&client.keys)?;
        let auth_id = auth.id.to_hex();
        client.send(json!(["AUTH", auth])).await?;
        client
            .wait_for_ok(&auth_id)
            .await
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

    /// Process one incoming frame (answers pings, surfaces closes). Call this
    /// in the idle loop so the connection's liveness is noticed promptly.
    pub async fn pump(&mut self) -> Result<()> {
        let msg = self
            .ws
            .next()
            .await
            .ok_or_else(|| anyhow!("relay closed the WebSocket"))??;
        match msg {
            Message::Ping(bytes) => self.ws.send(Message::Pong(bytes)).await?,
            Message::Close(frame) => bail!("relay closed connection: {frame:?}"),
            Message::Text(text) => log_unsolicited(&text),
            _ => {}
        }
        Ok(())
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }

    async fn publish(&mut self, event: Event) -> Result<()> {
        let id = event.id.to_hex();
        self.send(json!(["EVENT", event])).await?;
        self.wait_for_ok(&id).await
    }

    async fn fetch(&mut self, filter: Filter) -> Result<Vec<Event>> {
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

    async fn wait_for_ok(&mut self, event_id: &str) -> Result<()> {
        loop {
            let v = self.next_json().await?;
            match parse_ok(&v, event_id) {
                Some(Ok(())) => return Ok(()),
                Some(Err(reason)) => bail!("relay rejected event: {reason}"),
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
                Message::Text(text) => return Ok(serde_json::from_str(&text)?),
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

    async fn set_canvas(&mut self, markdown: &str) -> Result<()> {
        let event = buzz_sdk::builders::build_set_canvas(self.channel, markdown, None)?
            .sign_with_keys(&self.keys)?;
        self.publish(event).await.context("setting canvas")
    }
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

fn log_unsolicited(text: &str) {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if matches!(v.get(0).and_then(Value::as_str), Some("NOTICE" | "CLOSED")) {
            eprintln!("relay: {v}");
        }
    }
}

#[cfg(test)]
mod tests {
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
    /// is in `reject`), EOSE for every REQ. Returns the events it received.
    async fn fake_relay(reject: &'static [u16]) -> (String, tokio::task::JoinHandle<Vec<Event>>) {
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
            while let Some(Ok(msg)) = ws.next().await {
                let Message::Text(text) = msg else { continue };
                let v: Value = serde_json::from_str(&text).unwrap();
                match v[0].as_str() {
                    Some("EVENT") | Some("AUTH") => {
                        let ev = Event::from_json(v[1].to_string()).unwrap();
                        ev.verify().unwrap();
                        // NIP-42: auth events travel as AUTH, never as EVENT.
                        assert_eq!(v[0] == "AUTH", ev.kind == Kind::Authentication);
                        let ok = !reject.contains(&ev.kind.as_u16());
                        let reply = json!([
                            "OK",
                            ev.id.to_hex(),
                            ok,
                            if ok { "" } else { "blocked: nope" }
                        ]);
                        seen.push(ev);
                        ws.send(Message::Text(reply.to_string().into()))
                            .await
                            .unwrap();
                    }
                    Some("REQ") => {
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
