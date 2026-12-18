//! Inbound (v0.4): hand prompt text to one agent with
//! `herdr agent prompt <pane-id> <text>`. Arguments go straight to `execve`;
//! no shell is involved, so the text is never interpreted.

use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::process::Command;

/// Submission only (no `--wait`): herdr returns once text and Enter are written.
const TIMEOUT: Duration = Duration::from_secs(15);
/// Longest herdr error we pass back into the channel.
const MAX_ERR: usize = 200;

/// The exact argv after the binary. The caller has already refused text that
/// starts with `-` (herdr would read `--…` as an option).
pub fn argv<'a>(pane_id: &'a str, text: &'a str) -> [&'a str; 4] {
    ["agent", "prompt", pane_id, text]
}

pub async fn send(bin: &str, pane_id: &str, text: &str) -> Result<()> {
    let out = tokio::time::timeout(
        TIMEOUT,
        Command::new(bin)
            .args(argv(pane_id, text))
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("herdr agent prompt timed out")?
    .with_context(|| format!("running {bin}"))?;
    if !out.status.success() {
        bail!("{}", error_summary(&out.stdout, &out.stderr));
    }
    Ok(())
}

/// herdr prints `{"error":{"code":…,"message":…}}` on failure; prefer that.
fn error_summary(stdout: &[u8], stderr: &[u8]) -> String {
    let parsed = serde_json::from_slice::<serde_json::Value>(stdout)
        .ok()
        .and_then(|v| {
            let e = v.get("error")?;
            Some(format!(
                "{}: {}",
                e.get("code")?.as_str()?,
                e.get("message")?.as_str()?
            ))
        });
    let text = parsed.unwrap_or_else(|| {
        let err = String::from_utf8_lossy(stderr);
        let out = String::from_utf8_lossy(stdout);
        let s = if err.trim().is_empty() { out } else { err };
        s.trim().to_string()
    });
    let mut t: String = text.chars().take(MAX_ERR).collect();
    if text.chars().count() > MAX_ERR {
        t.push('…');
    }
    if t.is_empty() {
        "herdr agent prompt failed".into()
    } else {
        t
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A fake `herdr` that records each argv element (NUL-separated, so
    /// newlines inside arguments survive) and prints `stdout`.
    pub(crate) fn fake_herdr(
        dir: &std::path::Path,
        exit: i32,
        stdout: &str,
    ) -> (String, std::path::PathBuf) {
        let log = dir.join("argv");
        let bin = dir.join("herdr");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\n[ \"$1\" = __probe ] && exit 0\nfor a in \"$@\"; do printf '%s\\0' \"$a\" >> '{}'; done\nprintf '%s' '{}'\nexit {exit}\n",
                log.display(),
                stdout
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o700)).unwrap();
        // A test thread that forks while we hold the script open for writing
        // makes exec fail with ETXTBSY for a moment; wait until it runs.
        for _ in 0..100 {
            match std::process::Command::new(&bin).arg("__probe").status() {
                Ok(_) => break,
                Err(e) if e.raw_os_error() == Some(26) => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                Err(e) => panic!("fake herdr: {e}"),
            }
        }
        (bin.display().to_string(), log)
    }

    fn recorded(log: &std::path::Path) -> Vec<String> {
        std::fs::read_to_string(log)
            .unwrap()
            .split('\0')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    }

    #[tokio::test]
    async fn passes_text_as_one_argument_without_a_shell() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, log) = fake_herdr(dir.path(), 0, "{}");
        let canary = dir.path().join("pwned");
        let text = format!(
            "run tests; touch {} $(touch {}) `touch {}` \"q\" 'q'\nline two",
            canary.display(),
            canary.display(),
            canary.display()
        );
        send(&bin, "w1:p2", &text).await.unwrap();
        assert_eq!(
            recorded(&log),
            vec!["agent", "prompt", "w1:p2", text.as_str()]
        );
        assert!(!canary.exists(), "text must never reach a shell");
    }

    #[tokio::test]
    async fn herdr_errors_come_back_short() {
        let dir = tempfile::tempdir().unwrap();
        let (bin, _) = fake_herdr(
            dir.path(),
            1,
            r#"{"error":{"code":"agent_blocked","message":"agent is blocked"}}"#,
        );
        let err = send(&bin, "w1:p2", "go").await.unwrap_err();
        assert_eq!(format!("{err}"), "agent_blocked: agent is blocked");
        assert!(send("/nonexistent/herdr", "w1:p2", "go").await.is_err());
    }

    #[test]
    fn error_summary_falls_back_and_truncates() {
        assert_eq!(error_summary(b"", b"  boom \n"), "boom");
        assert_eq!(error_summary(b"", b""), "herdr agent prompt failed");
        let long = "x".repeat(500);
        assert_eq!(
            error_summary(long.as_bytes(), b"").chars().count(),
            MAX_ERR + 1
        );
    }
}
