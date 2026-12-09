# Monomail

Monomail is a fast, native mail client for macOS and Linux, built in Rust
with GPUI and the same look as [Monodrive](https://github.com/plyght/monodrive).
It covers what people expect from iCloud Mail, Gmail and Proton Mail, keeps
your mail on your computer, and runs as an MCP server so coding agents can
read, triage and send mail through the same code the window uses.

## What it does

- **Every kind of account.** IMAP and SMTP (iCloud, Fastmail, Yahoo, Outlook,
  your own server), JMAP (Fastmail, Stalwart), and Gmail through its own API,
  so labels and threads work as Gmail does. Sign-in uses passwords or app
  passwords, kept in the system keychain, or OAuth 2 with PKCE in the browser.
  Proton Mail works through Proton Mail Bridge, or, experimentally, by
  talking to Proton's API directly ("Proton Mail — built in", or
  `mm accounts add --preset proton-api`). Bridge is still the recommended way.
- **A unified inbox.** Inbox, Starred, Snoozed, Drafts, Sent, Archive, Junk
  and Trash across every account, and then each account's own folders or
  labels, nested.
- **Conversations.** Replies join their thread across folders, with each
  message folding open in the reader.
- **Search that understands mail.** `from:`, `to:`, `subject:`,
  `cc:`, `has:attachment`, `is:unread`, `is:starred`, `in:`, `label:`,
  `before:`, `after:` and plain words, over a local full-text index.
- **Safe HTML.** Messages are sanitized. Remote images and styles stay hidden
  until you load them or trust the sender, and tracking pixels are removed
  either way. On macOS they draw in a locked-down WebKit view with
  JavaScript off; elsewhere a native renderer draws them.
- **Triage.** Archive, Trash, Junk, Move, Mark Read, Star, Mute, Snooze and
  Undo, all optimistic: the list changes at once, and the server catches up
  from a queue that survives quitting.
- **Writing.** Reply, Reply All and Forward, several From addresses,
  signatures, contact suggestions, attachments, a forgotten-attachment
  warning, drafts that save as you type, Undo Send, and Send Later.
- **Extras.** Calendar invitations with Accept, Maybe and Decline, one-click
  unsubscribe, rules that file new mail, and OpenPGP signing and encryption
  that learns keys from Autocrypt headers.
- **Keyboard first.** The usual ⌘ shortcuts, plus Gmail's single keys: `c`,
  `r`, `a`, `f`, `e`, `#`, `!`, `s`, `j`, `k`, `o`, `m`, `b`, `z` and `/`.

## Build and run

```sh
cargo run -p monomail                # the app
cargo run -p monomail -- mcp         # the MCP server on stdio
cargo run -p monomail --example snapshot   # PNGs of the window, made-up mail
scripts/check                        # format, clippy and tests
scripts/bundle                       # macOS: Monomail (Dev).app, with its icon
```

The app icon is an Icon Composer project in `assets/prod` (release builds)
and `assets/dev` (dev builds); compiling it takes Xcode 26 or newer.

On Linux, GPUI needs the usual Wayland or X11, Vulkan and font
development packages.

Builds without `MONOMAIL_VERSION` set are dev builds, and keep their mail in
`Monomail (Dev)` (macOS, under Application Support) or `monomail-dev`
(Linux, under `$XDG_DATA_HOME`). `MONOMAIL_SUPPORT_DIR` overrides both.

## The command line

`mm` does from a terminal what the window does, through the same code, and
starts at once: it has no GPUI in it.

```sh
cargo install --path crates/monomail-cli    # or: cargo run -p monomail-cli -- ls

mm accounts add jo@icloud.com               # presets include Proton Mail Bridge
mm accounts add jo@proton.me --preset proton-api   # experimental, no Bridge
mm sync                                     # fetch new mail, send what's queued
mm ls --unread                              # the inbox, unread conversations
mm search from:ann has:attachment
mm show 812 --thread
mm archive 812 815                          # every change prints an undo id
mm undo
mm snooze 820 --until "monday 9am"
mm send --to ann@example.com -s Report --body - --attach report.pdf < note.txt
mm reply 812                                # writes in $EDITOR
```

Output is aligned and colored in a terminal, tab-separated when piped
(`--plain`), and JSON with `--json` (JSON Lines for lists), with stable field
names for scripts and agents. Changes show at once and reach the server
before `mm` exits, with a spinner and a timeout; `--offline` leaves them
queued for the app or `mm sync`. Sending waits out Undo Send with a countdown
that Ctrl-C cancels. Deleting forever, deleting a mailbox and removing an
account ask first, and need `--force` without a terminal. Every command's
`--help` has examples; `skills/monomail/SKILL.md` teaches an agent to use it.

`mm` reads its settings from `config.lua` in the support folder (or
`$MONOMAIL_CONFIG`), a Lua file with sections for the app too: see
[docs/config.md](docs/config.md), or run `mm config init`.

## For agents

`monomail mcp` serves the tools `list_accounts`, `list_mailboxes`,
`search_mail`, `read_message`, `read_thread`, `get_attachment`, `contacts`,
`act`, `delete_messages`, `undo`, `rsvp`, `unsubscribe`, `sync_now`,
`compose_draft`, `update_draft`, `list_drafts`, `discard_draft`, `send`,
`cancel_send` and `list_outbox`. `--profile all` adds `retry_send`,
`create_mailbox`, `rename_mailbox`, `delete_mailbox`, `list_rules` and
`save_rules`. Settings → Agents shows the config to paste into a coding
agent.

## Layout

- `crates/monomail-core`: everything but the window. The store, sync,
  backends, MIME, HTML, search, rules, PGP and the MCP server, all reached
  through `service::Mail`.
- `crates/monomail`: the GPUI app.
- `crates/monomail-cli`: `mm`, the command line.
- `vendor/`: GPUI, patched as Monodrive patches it.

See `AGENTS.md` for how the code is organized and `DESIGN.md` for the look.
Monomail borrows its toolkit from Monodrive; see `NOTICE`.

## License

MIT. See `LICENSE`.
