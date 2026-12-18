//! `init`: first-run setup. Creates files with mode 0600 and never overwrites.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result};
use nostr::ToBech32;

use crate::config::{config_dir, expand_tilde};

const EXAMPLE: &str = include_str!("../../config.example.toml");

/// Write `contents` to `path` only if it does not exist. Returns whether it wrote.
fn create_private(path: &Path, contents: &str) -> Result<bool> {
    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(mut f) => {
            f.write_all(contents.as_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(e).with_context(|| format!("creating {}", path.display())),
    }
}

pub fn run(config_path: &Path) -> Result<()> {
    let dir = config_dir()?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    if let Some(parent) = config_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    if create_private(config_path, EXAMPLE)? {
        println!(
            "wrote {} (edit relay_url, channel_id, machine)",
            config_path.display()
        );
    } else {
        println!("kept existing {}", config_path.display());
    }

    let key_path = dir.join("bot.nsec");
    if key_path != expand_tilde(Path::new("~/.config/herdr-buzz/bot.nsec")) {
        println!(
            "note: set buzz.key_file = \"{}\" in the config",
            key_path.display()
        );
    }
    let keys = nostr::Keys::generate();
    let nsec = keys.secret_key().to_bech32()?;
    if create_private(&key_path, &format!("{nsec}\n"))? {
        println!("generated bot key {}", key_path.display());
        println!("bot npub: {}", keys.public_key().to_bech32()?);
        println!("bot hex:  {}", keys.public_key().to_hex());
        println!(
            "next: add the bot pubkey to your relay roster, set key_file in the config, run `herdr-buzz doctor`"
        );
    } else {
        println!(
            "kept existing key {} (see `herdr-buzz doctor` for its pubkey)",
            key_path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn create_private_never_overwrites_and_is_0600() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("f");
        assert!(create_private(&p, "one").unwrap());
        assert!(!create_private(&p, "two").unwrap());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one");
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
