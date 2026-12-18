# Plan: v0.2 – v0.4

Goal: see every herdr agent (all hosts) in one Buzz channel, and message them from there.

## v0.2 — live board on the channel canvas

The channel canvas (kind 40100) is one markdown document per channel, stored as an
append-only revision stream. Several daemons (one per host) and humans share it, so the
bot never replaces the whole canvas:

- **Own section only.** Each daemon owns one block delimited by
  `<!-- herdr-buzz:begin <machine> -->` / `<!-- herdr-buzz:end <machine> -->`.
  It reads the head, splices its block in (or appends it), and leaves everything else
  byte-for-byte unchanged.
- **Compare-and-swap.** Writes carry `expected-revision` = the head it read (or `none`)
  and the SDK's writer-discipline timestamp (`build_set_canvas_after_head`). On a
  `conflict:` rejection (another host or a human wrote in between) it re-reads and
  retries, at most 3 times per sync.
- **Write only on change.** A new revision only when this host's table changed, no more
  often than `board.min_interval_secs` (default 15). A refresh every `board.refresh_secs`
  (default 600) keeps the "updated" stamp honest when nothing moves.
- **Offline marker.** On clean shutdown the block is rewritten as "daemon stopped at …",
  so a stale table is never mistaken for live state.
- Titles follow `buzz.include_titles` (off by default), same as messages.
- Config: `[board] enabled = true, min_interval_secs = 15, refresh_secs = 600`.
- `daemon --dry-run` prints the block whenever it would be written. `doctor` (online)
  checks the canvas is readable.
- Pure parts (splice, scheduling, timestamp formatting) live in `src/core/canvas.rs`
  with unit tests; relay read/CAS write are tested against the fake relay.

Open question for the live test: does Buzz desktop hide HTML comments in canvas
markdown? If they render as text, switch the markers to a less visible form.

## v0.3 — Claude Code hook enrichment

Status: built. Changes from the sketch below: SubagentStop is not recorded (a
subagent's last words would mislabel the pane); Notification types that are not
"waiting on you" (auth, quota) are ignored; hook text has its own switch,
`buzz.include_hook_text`; notes are tied to the pane's current turn rather than a
fixed age; the `init` wizard is deferred.

herdr says *that* an agent is blocked; Claude Code hooks say *why*.

- `herdr-buzz hook <event>` reads the hook JSON on stdin (Notification, Stop,
  SubagentStop), extracts the pane (`$HERDR_PANE_ID`), the notification text or last
  assistant message, and writes it to a per-pane spool file
  (`$XDG_STATE_HOME/herdr-buzz/hooks/<pane>.json`, 0600, size-capped). It never touches
  the network and always exits 0 quickly, so a broken bridge cannot stall Claude Code.
- The daemon attaches the newest spool entry (if fresh) to the matching blocked/finished
  message and board row. Redaction: hook text counts as title-class content and is only
  posted with `include_titles = true` (or a separate `include_hook_text`), truncated.
- Interactive `init` wizard (relay URL, channel, machine label), plus a printed
  `settings.json` hook snippet; nothing is written to Claude settings automatically.

## v0.4 — inbound @mention → `herdr agent prompt`

Status: built. Changes from the sketch below: `@Herdr Bot status|board|help` without a machine
is answered by every host; targets resolve by pane id, `workspace/label` or bare label, and the
allowlist also takes `workspace/*`; prompt text with control characters or a leading `-` is
refused (herdr's CLI has no `--` separator); strangers and stale events are logged but get no
reply; the daemon only self-adds to the channel when the member list does not already list it.

Remote control of agents that have shell access. Off unless explicitly enabled.

- Enabled only by `[inbound] enabled = true` **and** `daemon --enable-inbound`.
- **Owner allowlist:** `inbound.owners = ["npub…"]`. Events from any other pubkey are
  ignored (logged, no reply). Signature verified locally, not only by the relay.
- **Pane allowlist:** `inbound.panes = ["ws/label", …]`; targets resolve against the
  live snapshot by display name; unknown or non-allowlisted targets are refused.
- **Command grammar** (in a kind-9 message in the configured channel that `p`-tags the
  bot): `@Herdr Bot <machine> <pane> <text>`; `<machine>` lets one channel serve many
  hosts. Read-only verbs: `status`, `board`. Only verb with effect: prompt text, sent
  with `herdr agent prompt <target> <text>` as an argv (no shell). No `send-keys`, no
  key sequences, no Ctrl-C, nothing destructive. herdr itself rejects prompts to a
  blocked agent; we do not answer permission prompts remotely in v0.4.
- **Replay/abuse guards:** ignore events older than daemon start or > 5 min old, dedupe
  by event id, per-owner rate limit, max prompt length.
- **Audit log:** every inbound event that names the bot (accepted or refused) appended to
  `$XDG_STATE_HOME/herdr-buzz/inbound.log` (event id, author npub, target, decision,
  prompt length — not the prompt text by default), plus a threaded reply in the channel
  saying accepted/refused.
- Tests: grammar parser, allowlist decisions, replay guard, and an end-to-end fake relay
  test with a fake herdr CLI that records argv.
