# Changelog

All notable changes to this project are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow SemVer.

## [Unreleased]

### Added
- Context in messages: "needs you" pings name the hub (workspace) and say what
  the agent is waiting on (the hook now adds the pending tool call from the
  transcript, e.g. `Bash: git push origin main`; up to 300 chars); "finished"
  pings carry the first line of the final message.
- Answers: a prompt sent from the channel gets the agent's final message
  posted back into its thread when the turn ends (needs hook notes).
- Secret redaction (nsec, 64-hex, PEM private keys, common API tokens, JWTs,
  bearer tokens, URL credentials, `password=`-style values) on all agent text
  that is posted.
- Pane aliases: a workspace name resolves to its agent when it has exactly
  one; errors list the names that work. `inbound.default_host` makes the
  machine name optional.
- `[board] cheatsheet`: a cheat sheet section at the top of the canvas, the
  same text `@Herdr Bot help` returns.
- `[notify]` chat filter: `blocked_panes` and `finished_panes` (pane rules:
  `*`, `workspace/*`, `workspace/label`, pane id; `[]` = never) choose which
  transitions post a message. Defaults keep posting everything. Filtered
  before the throttle, so muted transitions use no rate budget. The board is
  unaffected. `doctor` and the daemon's startup log show the rules.
- Pane rules accept `*` (every pane), for `inbound.panes` too.
- Inbound commands (v0.4), off by default: owners @mention the bot
  (`@Herdr Bot <machine> <pane> <text>`) to prompt an allowlisted agent via
  `herdr agent prompt` (argv, no shell), or ask `status` / `board` / `help`.
  Needs `[inbound] enabled = true` and `daemon --enable-inbound`. Owner and pane
  allowlists, local signature check, replay/age/rate guards, prompt checks
  (length, control characters, leading `-`), threaded replies, and an audit log
  at `$XDG_STATE_HOME/herdr-buzz/inbound.log` without prompt text.
- `doctor`: inbound line (owners, pane rules and how many panes they match,
  herdr binary reachable).
- `hook` subcommand (v0.3): Claude Code Notification/Stop hook handler. Writes
  a per-pane note (permission prompt text, last assistant message) to
  `$XDG_STATE_HOME/herdr-buzz/hooks/` (0700/0600). No network, no config, no
  stdout, always exit 0. Stop falls back to the transcript tail when the
  event has no `last_assistant_message`.
- `buzz.include_hook_text` (default `false`): attach current-turn hook notes
  to blocked/finished messages and to blocked rows on the board.
- `doctor` reports hook note status.
- Live board (v0.2): the daemon keeps its own marked section of the channel
  canvas (kind 40100) up to date. Read-splice-write with compare-and-swap
  (`expected-revision`, SDK writer-discipline timestamps), retry on conflict,
  so other hosts' sections and human edits survive. Writes only on change
  (`board.min_interval_secs`, default 15) plus a periodic refresh
  (`board.refresh_secs`, default 600); "stopped" marker on clean shutdown.
  `[board] enabled = false` turns it off.
- `doctor` reports the board settings and, online, whether the canvas is
  readable and this host's section exists.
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

### Changed
- daemon: skip the channel self-add when the member list already has the bot
  (the relay refused re-adding the channel owner as `bot`, logging a warning
  on every connect).
- systemd unit: starts after `herdr.service` and waits up to 60s for the herdr
  socket before launching; `TimeoutStopSec=15` so the "stopped" board marker
  gets written on stop.

### Fixed (found in live testing)
- `wss://` relays panicked on connect: no rustls crypto provider was selected.
  aws-lc-rs is now installed at startup.
- Channel self-add was rejected as "missing p tag": nostr 0.44 drops a `p` tag
  naming the signer unless `allow_self_tagging()` is set (upstream
  `countdown-bot` has the same issue).
