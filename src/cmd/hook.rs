//! `hook`: Claude Code hook handler (Notification, Stop). Reads the hook JSON
//! on stdin and records a note for this herdr pane in the local spool.
//!
//! Contract with Claude Code: never print to stdout (a Stop hook's stdout JSON
//! can keep Claude working), always exit 0, finish fast, no network, no config
//! needed. Outside a herdr pane it does nothing.

use std::io::Read;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::core::hooks::{
    clean, last_assistant_text, parse_hook_input, HookKind, HookNote, MAX_STORED,
};
use crate::spool;

/// Hook stdin larger than this is truncated (it is never this big in practice).
const MAX_STDIN: u64 = 1024 * 1024;
/// How much of the transcript's end to scan when Stop carries no text.
const TRANSCRIPT_TAIL: u64 = 256 * 1024;

/// Entry point: errors are swallowed (reported on stderr only with
/// `HERDR_BUZZ_DEBUG=1`) so a hook can never disturb Claude Code.
pub fn run() {
    if let Err(e) = record(
        std::env::var("HERDR_PANE_ID").ok().as_deref(),
        std::io::stdin(),
    ) {
        if std::env::var_os("HERDR_BUZZ_DEBUG").is_some_and(|v| v == "1") {
            eprintln!("herdr-buzz hook: {e:#}");
        }
    }
}

fn record(pane_id: Option<&str>, stdin: impl Read) -> Result<()> {
    let Some(pane_id) = pane_id.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(()); // not inside a herdr pane
    };
    let dir = spool::hooks_dir()?;
    record_into(&dir, pane_id, stdin, now())
}

fn record_into(dir: &Path, pane_id: &str, stdin: impl Read, at: u64) -> Result<()> {
    let mut raw = Vec::new();
    stdin.take(MAX_STDIN).read_to_end(&mut raw)?;
    let v: serde_json::Value = serde_json::from_slice(&raw).context("hook stdin is not JSON")?;
    let Some(input) = parse_hook_input(&v) else {
        return Ok(());
    };
    let text = input
        .text
        .or_else(|| match (input.kind, &input.transcript_path) {
            (HookKind::Stop, Some(path)) => spool::read_tail(Path::new(path), TRANSCRIPT_TAIL)
                .ok()
                .and_then(|tail| last_assistant_text(&tail)),
            _ => None,
        });
    let Some(text) = text
        .map(|t| clean(&t, MAX_STORED))
        .filter(|t| !t.is_empty())
    else {
        return Ok(());
    };
    spool::write_note(
        dir,
        &HookNote {
            pane_id: pane_id.to_string(),
            kind: input.kind,
            text,
            at,
        },
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn feed(dir: &Path, v: serde_json::Value) -> Result<()> {
        record_into(dir, "wS:p1", v.to_string().as_bytes(), 7)
    }

    #[test]
    fn notification_is_recorded() {
        let tmp = tempfile::tempdir().unwrap();
        feed(
            tmp.path(),
            json!({
                "hook_event_name": "Notification",
                "notification_type": "permission_prompt",
                "message": "Claude needs your permission\nto use Bash"
            }),
        )
        .unwrap();
        let n = &spool::read_notes(tmp.path())["wS:p1"];
        assert_eq!(n.kind, HookKind::Notification);
        assert_eq!(n.text, "Claude needs your permission to use Bash");
        assert_eq!(n.at, 7);
    }

    #[test]
    fn stop_falls_back_to_transcript() {
        let tmp = tempfile::tempdir().unwrap();
        let transcript = tmp.path().join("t.jsonl");
        std::fs::write(
            &transcript,
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"Tests pass."}]}})
                .to_string(),
        )
        .unwrap();
        let spool_dir = tmp.path().join("hooks");
        feed(
            &spool_dir,
            json!({"hook_event_name": "Stop", "transcript_path": transcript}),
        )
        .unwrap();
        assert_eq!(spool::read_notes(&spool_dir)["wS:p1"].text, "Tests pass.");
    }

    #[test]
    fn irrelevant_or_empty_input_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        feed(tmp.path(), json!({"hook_event_name": "PreToolUse"})).unwrap();
        feed(tmp.path(), json!({"hook_event_name": "Stop"})).unwrap();
        assert!(record_into(tmp.path(), "p", &b"not json"[..], 1).is_err());
        assert!(spool::read_notes(tmp.path()).is_empty());
    }

    #[test]
    fn outside_herdr_does_nothing() {
        record(None, &b"garbage"[..]).unwrap();
        record(Some("  "), &b"garbage"[..]).unwrap();
    }
}
