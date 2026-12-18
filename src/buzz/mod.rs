//! Buzz adapter: where messages go.

pub mod relay;

use std::future::Future;

use anyhow::Result;

use crate::core::canvas::{splice_at, Place};

/// The live canvas revision a write is composed against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanvasHead {
    /// 64-hex event id.
    pub id: String,
    pub created_at: u64,
    pub content: String,
}

/// Result of a compare-and-swap canvas write.
#[derive(Debug, PartialEq, Eq)]
pub enum CanvasWrite {
    Written,
    /// The head moved since it was read (another host or a human wrote).
    Conflict(String),
}

/// Something that accepts channel writes.
pub trait BuzzSink {
    /// Post a markdown message (kind 9) to the configured channel.
    fn post_message(&mut self, text: &str) -> impl Future<Output = Result<()>> + Send;
    /// Current canvas head (kind 40100), if the channel has one.
    fn get_canvas(&mut self) -> impl Future<Output = Result<Option<CanvasHead>>> + Send;
    /// Write the whole canvas, conditional on `base` still being the head
    /// (`None` = "no canvas yet").
    fn put_canvas(
        &mut self,
        content: &str,
        base: Option<&CanvasHead>,
    ) -> impl Future<Output = Result<CanvasWrite>> + Send;
}

/// Conflict retries per sync before giving up until the next tick.
pub const MAX_CANVAS_ATTEMPTS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum SyncOutcome {
    /// Our section already matched; no revision written.
    Unchanged,
    Written,
    /// Lost the race `MAX_CANVAS_ATTEMPTS` times in a row.
    GaveUp,
}

/// Put `body` into this machine's section of the channel canvas: read the
/// head, splice, write with compare-and-swap, re-read and retry on conflict.
#[cfg(test)]
pub async fn sync_canvas_section<S: BuzzSink>(
    sink: &mut S,
    machine: &str,
    body: &str,
) -> Result<SyncOutcome> {
    sync_canvas(sink, &[(machine, body, Place::Bottom)]).await
}

/// Several sections in one compare-and-swap write: `(id, body, place)`.
pub async fn sync_canvas<S: BuzzSink>(
    sink: &mut S,
    sections: &[(&str, &str, Place)],
) -> Result<SyncOutcome> {
    for _ in 0..MAX_CANVAS_ATTEMPTS {
        let head = sink.get_canvas().await?;
        let current = head.as_ref().map(|h| h.content.as_str()).unwrap_or("");
        let next = sections
            .iter()
            .fold(current.to_string(), |c, (id, body, place)| {
                splice_at(&c, id, body, *place)
            });
        if head.is_some() && next == current {
            return Ok(SyncOutcome::Unchanged);
        }
        match sink.put_canvas(&next, head.as_ref()).await? {
            CanvasWrite::Written => return Ok(SyncOutcome::Written),
            CanvasWrite::Conflict(reason) => eprintln!("canvas conflict, retrying: {reason}"),
        }
    }
    Ok(SyncOutcome::GaveUp)
}

#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// In-memory canvas with an optional "someone else writes first" hook.
    #[derive(Default)]
    pub struct MemSink {
        pub head: Option<CanvasHead>,
        pub writes: usize,
        /// Before each of our next N writes, another writer replaces the canvas.
        pub interfere: usize,
        seq: u64,
    }

    impl MemSink {
        pub fn with_canvas(content: &str) -> Self {
            let mut s = Self::default();
            s.install(content);
            s
        }

        fn install(&mut self, content: &str) {
            self.seq += 1;
            self.head = Some(CanvasHead {
                id: format!("{:064x}", self.seq),
                created_at: self.seq,
                content: content.to_string(),
            });
        }
    }

    impl BuzzSink for MemSink {
        async fn post_message(&mut self, _text: &str) -> Result<()> {
            Ok(())
        }

        async fn get_canvas(&mut self) -> Result<Option<CanvasHead>> {
            Ok(self.head.clone())
        }

        async fn put_canvas(
            &mut self,
            content: &str,
            base: Option<&CanvasHead>,
        ) -> Result<CanvasWrite> {
            if self.interfere > 0 {
                self.interfere -= 1;
                let other = format!(
                    "{}\nhuman edit {}",
                    self.head.as_ref().map(|h| h.content.as_str()).unwrap_or(""),
                    self.seq
                );
                self.install(&other);
            }
            if base.map(|b| &b.id) != self.head.as_ref().map(|h| &h.id) {
                return Ok(CanvasWrite::Conflict("canvas changed".into()));
            }
            self.writes += 1;
            self.install(content);
            Ok(CanvasWrite::Written)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::MemSink;
    use super::*;

    #[tokio::test]
    async fn first_write_creates_canvas() {
        let mut s = MemSink::default();
        let out = sync_canvas_section(&mut s, "box", "T1").await.unwrap();
        assert_eq!(out, SyncOutcome::Written);
        assert!(s.head.unwrap().content.contains("T1"));
    }

    #[tokio::test]
    async fn unchanged_section_writes_nothing() {
        let mut s = MemSink::with_canvas("notes");
        sync_canvas_section(&mut s, "box", "T1").await.unwrap();
        let out = sync_canvas_section(&mut s, "box", "T1").await.unwrap();
        assert_eq!(out, SyncOutcome::Unchanged);
        assert_eq!(s.writes, 1);
    }

    #[tokio::test]
    async fn conflict_rereads_and_keeps_the_other_edit() {
        let mut s = MemSink::with_canvas("notes");
        s.interfere = 1;
        let out = sync_canvas_section(&mut s, "box", "T1").await.unwrap();
        assert_eq!(out, SyncOutcome::Written);
        let c = s.head.unwrap().content;
        assert!(c.contains("human edit") && c.contains("T1"), "{c}");
    }

    #[tokio::test]
    async fn gives_up_after_repeated_conflicts() {
        let mut s = MemSink::with_canvas("notes");
        s.interfere = MAX_CANVAS_ATTEMPTS;
        let out = sync_canvas_section(&mut s, "box", "T1").await.unwrap();
        assert_eq!(out, SyncOutcome::GaveUp);
        assert_eq!(s.writes, 0);
    }
}
