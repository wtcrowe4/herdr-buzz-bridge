# Security

## Secrets

- The bot's secret key lives only in your config dir (default
  `~/.config/herdr-buzz/bot.nsec`). `herdr-buzz` refuses to load it unless it is
  mode 0600, and `init` creates it that way.
- Nothing identifying (keys, npubs, relay URLs, channel ids, hostnames) belongs in
  this repository. gitleaks runs in the pre-commit hook and in CI with extra rules
  for Nostr keys and tailnet hostnames (`.gitleaks.toml`).
- If a key ever leaks: remove the bot pubkey from the relay roster, generate a new
  key (`rm` the old file, `herdr-buzz init`), and add the new pubkey.

## What the bot can see and send

The bot is **outbound only** (through v0.3). It reads herdr's pane list and
posts short status lines to one channel, plus a board table in its own section
of that channel's canvas: machine label, workspace/pane labels, agent name and
status. It does not read pane output, working directories, or anything else.
Canvas revisions are kept as history by the relay, so anything the board ever
showed stays in the canvas history; the same title rule applies to it.

**Hook notes are free text.** `herdr-buzz hook` stores Claude Code's
permission-prompt text and last assistant message locally (0600 files under
`$XDG_STATE_HOME/herdr-buzz/hooks`). They are posted only with
`buzz.include_hook_text = true`, which is off by default; an agent's last
message can quote code, paths, secrets it printed, or customer names.

**Terminal titles can leak task names.** Agents (Claude Code and others) write
their current task into the terminal title, which may name a project, customer,
ticket or file. Titles are therefore dropped before anything is rendered unless
you set `buzz.include_titles = true`. Only enable it for a channel whose members
may see those task names. Workspace and pane labels are always posted; keep them
neutral, or restrict reporting with `herdr.workspaces`.

## Inbound commands (planned, v0.4)

A later version may accept @mention commands that act on panes. Agents often run
with relaxed or bypassed permission prompts, so anyone who can drive a pane can
effectively run code on the host. Inbound will therefore be:

- off by default, enabled only with `--enable-inbound`;
- restricted to an explicit owner-pubkey allowlist;
- restricted to an explicit pane/workspace allowlist.

Do not enable it on a channel whose membership you do not fully control.

## Reporting

Open a private security advisory on the GitHub repository.
