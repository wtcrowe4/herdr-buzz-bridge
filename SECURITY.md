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

v0.1 is **outbound only**. It reads herdr's pane list (workspace/pane labels,
agent name, status, terminal title) and posts short status lines to one channel.
It does not read pane output, working directories, or anything else. Terminal
titles are posted as-is; agents put their current task there, so treat the
channel as being as private as those titles.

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
