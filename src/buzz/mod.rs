//! Buzz adapter: where messages go.

pub mod relay;

use std::future::Future;

use anyhow::Result;

/// Something that accepts channel writes.
pub trait BuzzSink {
    /// Post a markdown message (kind 9) to the configured channel.
    fn post_message(&mut self, text: &str) -> impl Future<Output = Result<()>> + Send;
    /// Replace the channel canvas (kind 40100).
    #[allow(dead_code)] // wired up in v0.2 (live board)
    fn set_canvas(&mut self, markdown: &str) -> impl Future<Output = Result<()>> + Send;
}
