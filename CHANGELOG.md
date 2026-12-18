# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow SemVer.

## [Unreleased]

### Added
- `daemon`: polls herdr (socket API or CLI) and posts `-> blocked` and
  `working/blocked -> done/idle` transitions to a Buzz channel; startup baseline,
  per-pane cooldown, rate limit with skipped-count, reconnect with backoff,
  `--dry-run`.
- `buzz.include_titles` (default `false`): terminal titles, which can leak task
  names, are redacted unless enabled.
- `doctor`: config, key permissions, herdr reachability, relay auth and channel
  membership checks.
- `board`: markdown table of agent panes.
- `init`: creates config dir, config and bot key (0600, never overwrites).
- Buzz bot identity: NIP-42 auth, kind:0 profile, NIP-29 kind:9000 self-add with
  `role=bot`; `buzz-sdk` pinned to `block/buzz@af7430b2`.
- CI (fmt, clippy `-D warnings`, tests, gitleaks), lefthook hooks, systemd user unit.
