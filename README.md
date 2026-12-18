# herdr-buzz-bridge

**Herdr Bot** for [Buzz](https://github.com/block/buzz): watches the coding agents running in
[herdr](https://herdr.dev), posts to a Buzz channel when one needs you or finishes, and keeps a
live board of every agent on the channel canvas.

```
`desktop` 🔴 **api/reviewer** (claude) is **blocked** — needs you
`desktop` ✅ **docs/w2:p1** (claude) finished (done) · Update docs   ← with include_titles = true
```

It is a standalone Rust binary and a first-class Buzz bot: its own keypair, NIP-42 auth,
a kind:0 profile ("Herdr Bot"), and a NIP-29 kind:9000 self-add with `role=bot`.
It is not a fork of Buzz.

## Status

v0.2 — transitions + live board. See [Roadmap](#roadmap).

| Command | What it does |
|---|---|
| `herdr-buzz init` | Creates `~/.config/herdr-buzz/` (0700), a config file and a bot key (both 0600). Never overwrites. Prints the bot pubkey. |
| `herdr-buzz doctor [--offline]` | Checks config, key permissions, herdr reachability, relay auth (= bot is on the relay roster) and channel membership. |
| `herdr-buzz daemon [--dry-run]` | Polls herdr, posts `-> blocked` and `working -> done/idle` transitions, and keeps this host's section of the channel canvas current. `--dry-run` prints instead of posting. |
| `herdr-buzz board` | Prints a markdown table of all agent panes (local only). |

## Setup

```sh
cargo install --git https://github.com/wtcrowe4/herdr-buzz-bridge --locked
herdr-buzz init
```

1. Add the printed bot pubkey to your relay's member roster (closed relays only accept roster keys).
2. Edit `~/.config/herdr-buzz/config.toml`: `machine`, `buzz.relay_url`, `buzz.channel_id`.
   See [`config.example.toml`](config.example.toml) for every option.
3. `herdr-buzz doctor` until it reports no failures.
4. `herdr-buzz daemon --dry-run` to see what it would post, then run it for real, e.g. via
   the [systemd user unit](systemd/herdr-buzz.service).

Run one daemon per herdr host; `machine` labels which host a message came from.

**Terminal titles are off by default.** Agents put their current task in the terminal title
(e.g. a ticket, customer or project name). Set `buzz.include_titles = true` only for channels
where that is fine to share; it applies to messages and the board alike.

## How it works

- **herdr is the source of truth.** Every `poll_interval_secs` the daemon asks herdr's JSON socket
  API (`workspace.list`, `pane.list`; or the `herdr` CLI with `source = "cli"`) for every pane's
  `agent_status`. This works for any agent herdr detects, not only Claude Code.
- **Diff, then throttle.** Consecutive snapshots are diffed into events. The first poll is a
  baseline only, so restarting never floods the channel. Repeats of the same (pane, event)
  inside `cooldown_secs` are dropped, and at most `max_messages` go out per `window_secs`;
  anything cut by the rate limit is counted and reported in the next message.
- **Live board on the canvas.** The channel canvas is one markdown document shared by every
  host and by people. Each daemon owns only the block between
  `<!-- herdr-buzz:begin <machine> -->` and `<!-- herdr-buzz:end <machine> -->`: it reads the
  head, splices its block in (appending it the first time), and writes with Buzz's
  compare-and-swap (`expected-revision`). If someone else wrote in between it re-reads and
  retries, so other hosts' tables and human notes are never overwritten. A new revision is only
  written when the table changed (at most every `board.min_interval_secs`, default 15) or every
  `board.refresh_secs` (default 600) to keep the "updated" stamp honest. On a clean shutdown
  the block says the daemon stopped. Turn it off with `board.enabled = false`.
- **Resilient delivery.** If the relay is down, messages queue (max 20) and the daemon reconnects
  with exponential backoff. Messages the relay explicitly rejects are dropped, not retried.

## Security

See [SECURITY.md](SECURITY.md). In short: the bot key never leaves your config dir and must be
mode 0600, the repo is scanned with gitleaks, v0.1 is outbound-only, and terminal titles
(which can leak task names) are only posted with `include_titles = true`.

## Roadmap

- **v0.1** — scaffold, CI, gitleaks; `doctor`; `daemon` posts transitions.
- **v0.2** — live board on the channel canvas. ← you are here
- **v0.3** — `hook` subcommand for Claude Code Notification/Stop hooks (blocked reason, last
  message) as optional enrichment; interactive `init` wizard.
- **v0.4** — inbound @mention commands, off by default (`--enable-inbound`, owner allowlist,
  pane allowlist).
- **v1.0** — release binaries.

Design notes for v0.2–v0.4: [docs/PLAN.md](docs/PLAN.md).

## Development

Prerequisites: Rust stable (1.88+), [`gitleaks`](https://github.com/gitleaks/gitleaks) and
[`lefthook`](https://github.com/evilmartians/lefthook) on `PATH`, herdr 0.9.4+ for live runs.

```sh
# go users: go install github.com/zricethezav/gitleaks/v8@latest
#           go install github.com/evilmartians/lefthook@latest
lefthook install          # pre-commit: gitleaks + fmt; pre-push: gitleaks + clippy
cargo test                # unit tests + fake-relay tests; no network, no herdr needed
cargo clippy --all-targets -- -D warnings
cargo run -- board        # needs a config + running herdr
cargo run -- daemon --dry-run
```

Use a throwaway config while developing: `XDG_CONFIG_HOME=/tmp/hb cargo run -- init`.

**Pinned upstream.** `buzz-sdk` is a git dependency pinned to
[`block/buzz@af7430b2`](https://github.com/block/buzz/commit/af7430b27f228583df270f1c65befba66b7ac0ae)
(`af7430b27f228583df270f1c65befba66b7ac0ae`). The relay client is modelled on that commit's
`examples/countdown-bot`. Bump the `rev` in `Cargo.toml` deliberately and update this line.
Live-tested against a self-hosted relay running the same commit (`ghcr.io/block/buzz:sha-af7430b`):
NIP-42 auth, profile, kind:9000 `role=bot` self-add and kind:9 posts all accepted.
Older relay builds may reject the self-add; then add the bot to the channel as an admin.

**Layout** (ports and adapters):

```
src/core/     pure logic, unit-tested: model, diff, throttle, board (rendering), bridge (poll -> message),
              canvas (section splice + write schedule)
src/herdr/    HerdrSource trait; socket + CLI impls share one parser
src/buzz/     BuzzSink trait + canvas CAS sync; RelayClient (WebSocket + NIP-42, events from buzz-sdk)
src/cmd/      daemon, doctor, board, init
src/config.rs TOML + validation, XDG paths, key loading (0600 enforced)
tests/fixtures/  scrubbed real `herdr workspace list` / `pane list` captures
```

**Rules for this public repo:** no keys, npubs, relay URLs, channel UUIDs, hostnames, IPs or
usernames — not in code, fixtures, commits or PR text. Real values live only in
`$XDG_CONFIG_HOME/herdr-buzz/`. Conventional commits; work on branches, PR into `main`.

## License

MIT
