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

v0.4 — transitions, live board, optional Claude Code hook notes, optional inbound commands
(off by default). See [Roadmap](#roadmap).

| Command | What it does |
|---|---|
| `herdr-buzz init` | Creates `~/.config/herdr-buzz/` (0700), a config file and a bot key (both 0600). Never overwrites. Prints the bot pubkey. |
| `herdr-buzz doctor [--offline]` | Checks config, key permissions, herdr reachability, relay auth (= bot is on the relay roster) and channel membership. |
| `herdr-buzz daemon [--dry-run] [--enable-inbound]` | Polls herdr, posts `-> blocked` and `working -> done/idle` transitions, and keeps this host's section of the channel canvas current. `--dry-run` prints instead of posting. `--enable-inbound` (plus `[inbound] enabled = true`) obeys owner @mentions; see [Inbound commands](#inbound-commands-optional-off-by-default). |
| `herdr-buzz board` | Prints a markdown table of all agent panes (local only). |
| `herdr-buzz hook` | Claude Code hook handler (Notification, Stop). Records a local note per pane; see [Claude Code hooks](#claude-code-hooks-optional). |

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

## Claude Code hooks (optional)

herdr knows *that* an agent is blocked or finished; Claude Code hooks know *why*. With the
hooks installed and `buzz.include_hook_text = true`, messages and the board carry it:

```
`desktop` 🔴 **api/reviewer** (claude) is **blocked** — needs you — “Claude needs your permission to use Bash”
`desktop` ✅ **api/reviewer** (claude) finished (done) — “Fixed the flaky test; all 56 pass.”
```

`herdr-buzz hook` reads the hook's JSON on stdin and writes one small note per herdr pane
(`$HERDR_PANE_ID`) to `$XDG_STATE_HOME/herdr-buzz/hooks/` (dir 0700, files 0600). It never
touches the network, needs no config, prints nothing and always exits 0, so it cannot slow
down or redirect Claude Code. Outside herdr it does nothing. It records Notification events
that mean "waiting on you" (permission prompt, idle prompt, questions) and Stop (the final
assistant message). SubagentStop is ignored.

The daemon only reads those notes when `buzz.include_hook_text = true` (default `false`:
it is free text from the agent and can contain code, paths or customer names). A note is
only attached if it was written during the agent's current turn, so an old message is
never shown with a new event.

Install by merging this into the `hooks` object of `~/.claude/settings.json` (keep any
hooks you already have; `herdr-buzz` must be on Claude Code's `PATH`):

```json
{
  "hooks": {
    "Notification": [
      {
        "matcher": "permission_prompt|idle_prompt|elicitation_dialog|agent_needs_input",
        "hooks": [{ "type": "command", "command": "herdr-buzz hook", "async": true, "timeout": 10 }]
      }
    ],
    "Stop": [
      {
        "hooks": [{ "type": "command", "command": "herdr-buzz hook", "async": true, "timeout": 10 }]
      }
    ]
  }
}
```

`async` keeps the hook off Claude's critical path. Restart Claude Code sessions to pick it
up, then `herdr-buzz doctor` shows how many pane notes exist.

## Inbound commands (optional, off by default)

Owners can @mention the bot in the channel to prompt an agent:

```text
@Herdr Bot <machine> <pane> <text>        send <text> to one agent (then Enter)
@Herdr Bot <pane> <text>                  same, with [inbound] default_host = true
@Herdr Bot <machine> status|board|help    read-only, this host
@Herdr Bot status                         read-only, every host answers
```

`<pane>` is a pane id (`w1:p2`), `workspace/label` as shown on the board, a bare pane label, or a
workspace name when that workspace has one agent (`tsh`). Unknown or ambiguous names get a reply
listing what works. The bot answers in a thread: sent, refused (and why), or what herdr said.
With `buzz.include_hook_text = true` and the Claude Code hooks installed, the agent's final
message for that turn is posted back into the same thread (redacted, up to 1,500 characters).

`[board] cheatsheet = true` keeps a cheat sheet (the same text `@Herdr Bot help` returns) in its
own section at the top of the channel canvas, above the board.

This is remote control of agents that have shell access, so every layer defaults to "no":

- **Two switches.** `[inbound] enabled = true` in the config **and** `daemon --enable-inbound`.
  Either alone logs why inbound is off.
- **Owners only.** `inbound.owners` lists the pubkeys (npub or hex) it obeys. Everyone else is
  ignored and gets no reply. Signatures are verified locally, not only by the relay.
- **Allowlisted panes only.** `inbound.panes` takes `workspace/label`, a pane id,
  `workspace/*`, or `*` (every pane). Unknown, ambiguous, non-agent and non-allowlisted targets are refused.
- **Prompt text only.** It runs `herdr agent prompt <pane-id> <text>` as an argv (no shell). There
  are no key sequences, no Ctrl-C, no answering permission prompts: a blocked agent is refused
  and must be answered at the machine. Text with control characters, or starting with `-`, is
  refused; `max_prompt_chars` (default 2000) caps the length.
- **Replay and abuse guards.** Commands sent before the daemon started, older than
  `max_age_secs` (default 300) or dated in the future are ignored; repeats are dropped by event
  id; each owner gets `rate_max` commands per `rate_window_secs` (default 5 per 60 s).
- **Audit log.** Every command that names the bot (obeyed or not) is appended to
  `$XDG_STATE_HOME/herdr-buzz/inbound.log` (0600): event id, author npub, target, decision,
  reason and prompt length, never the prompt text.

Under systemd, `herdr` is often not on the unit's `PATH`: set `[herdr] bin` to an absolute path.
`doctor` warns about this, an empty pane allowlist, and rules that match no pane.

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
- **Choose what pings you.** `[notify]` picks which transitions become chat messages (and so
  notifications), per event type, with the same pane rules as `inbound.panes`:
  `blocked_panes` (needs you) and `finished_panes` (working -> done/idle). Both default to
  `["*"]`. On a busy host, `finished_panes = []` (or just the panes you care about) keeps the
  channel to "needs you" pings; the board still shows every agent's state.
- **Resilient delivery.** If the relay is down, messages queue (max 20) and the daemon reconnects
  with exponential backoff. Messages the relay explicitly rejects are dropped, not retried.

## Security

See [SECURITY.md](SECURITY.md). In short: the bot key never leaves your config dir and must be
mode 0600, the repo is scanned with gitleaks, inbound commands are off unless both switches are
on, and terminal titles (which can leak task names) are only posted with `include_titles = true`.

## Roadmap

- **v0.1** — scaffold, CI, gitleaks; `doctor`; `daemon` posts transitions.
- **v0.2** — live board on the channel canvas.
- **v0.3** — `hook` subcommand for Claude Code Notification/Stop hooks (blocked reason, last
  message) as optional enrichment. (interactive `init` wizard moved later)
- **v0.4** — inbound @mention commands, off by default (`--enable-inbound`, owner allowlist,
  pane allowlist). ← you are here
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
              canvas (section splice + write schedule), hooks (hook input, note freshness)
src/herdr/    HerdrSource trait; socket + CLI impls share one parser
src/buzz/     BuzzSink trait + canvas CAS sync; RelayClient (WebSocket + NIP-42, events from buzz-sdk)
src/cmd/      daemon, doctor, board, init, hook
src/spool.rs  hook note files ($XDG_STATE_HOME/herdr-buzz/hooks)
src/config.rs TOML + validation, XDG paths, key loading (0600 enforced)
tests/fixtures/  scrubbed real `herdr workspace list` / `pane list` captures
```

**Rules for this public repo:** no keys, npubs, relay URLs, channel UUIDs, hostnames, IPs or
usernames — not in code, fixtures, commits or PR text. Real values live only in
`$XDG_CONFIG_HOME/herdr-buzz/`. Conventional commits; work on branches, PR into `main`.

## License

MIT
