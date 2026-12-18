//! Hook note spool: one small JSON file per pane under
//! `$XDG_STATE_HOME/herdr-buzz/hooks/` (dir 0700, files 0600). Written by
//! `herdr-buzz hook`, read by the daemon. Local only; never sent anywhere
//! unless `buzz.include_hook_text = true`.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::config::APP_DIR;
use crate::core::hooks::{HookNote, Notes};

/// Files bigger than this are not notes we wrote; skip them.
const MAX_FILE: u64 = 16 * 1024;

/// `$XDG_STATE_HOME` or `~/.local/state`.
fn xdg_state_home() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home).join(".local").join("state"))
}

pub fn hooks_dir() -> Result<PathBuf> {
    Ok(xdg_state_home()?.join(APP_DIR).join("hooks"))
}

/// Pane id -> file name: `[A-Za-z0-9._-]`, anything else `_`.
fn file_name(pane_id: &str) -> String {
    let safe: String = pane_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{safe}.json")
}

/// Atomically replace this pane's note (write temp file, then rename).
pub fn write_note(dir: &Path, note: &HookNote) -> Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(file_name(&note.pane_id));
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        file_name(&note.pane_id),
        std::process::id()
    ));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("creating {}", tmp.display()))?;
        f.write_all(serde_json::to_string(note)?.as_bytes())?;
    }
    std::fs::rename(&tmp, &path).with_context(|| format!("writing {}", path.display()))
}

/// Every readable note, keyed by pane id. A missing dir means no notes;
/// unreadable, oversized or malformed files are skipped.
pub fn read_notes(dir: &Path) -> Notes {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Notes::new();
    };
    let mut notes = Notes::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() || meta.len() > MAX_FILE {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(note) = serde_json::from_str::<HookNote>(&text) {
            notes.insert(note.pane_id.clone(), note);
        }
    }
    notes
}

/// The last `max` bytes of a file, from a UTF-8 boundary-safe point.
pub fn read_tail(path: &Path, max: u64) -> Result<String> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(max)))?;
    let mut buf = Vec::new();
    f.take(max).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::hooks::HookKind;
    use std::os::unix::fs::PermissionsExt;

    fn note(pane: &str, text: &str) -> HookNote {
        HookNote {
            pane_id: pane.into(),
            kind: HookKind::Notification,
            text: text.into(),
            at: 42,
        }
    }

    #[test]
    fn write_then_read_with_private_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("hooks");
        write_note(&dir, &note("wS:p1", "first")).unwrap();
        write_note(&dir, &note("wS:p1", "second")).unwrap();
        write_note(&dir, &note("w2:p3", "other")).unwrap();

        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&dir.join("wS_p1.json")), 0o600);

        let notes = read_notes(&dir);
        assert_eq!(notes.len(), 2);
        assert_eq!(notes["wS:p1"].text, "second");
        // No temp files left behind.
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
    }

    #[test]
    fn junk_is_skipped_and_missing_dir_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_notes(&tmp.path().join("nope")).is_empty());
        std::fs::write(tmp.path().join("bad.json"), "{not json").unwrap();
        std::fs::write(tmp.path().join("big.json"), "x".repeat(20_000)).unwrap();
        std::fs::write(tmp.path().join("other.txt"), "hi").unwrap();
        assert!(read_notes(tmp.path()).is_empty());
    }

    #[test]
    fn tail_reads_end_of_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("t");
        std::fs::write(&p, "0123456789").unwrap();
        assert_eq!(read_tail(&p, 4).unwrap(), "6789");
        assert_eq!(read_tail(&p, 100).unwrap(), "0123456789");
    }
}
