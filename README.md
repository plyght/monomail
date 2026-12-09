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
```

On Linux, GPUI needs the usual Wayland or X11, Vulkan and font
development packages.

Builds without `MONOMAIL_VERSION` set are dev builds, and keep their mail in
`Monomail (Dev)` (macOS, under Application Support) or `monomail-dev`
(Linux, under `$XDG_DATA_HOME`). `MONOMAIL_SUPPORT_DIR` overrides both.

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
- `vendor/`: GPUI, patched as Monodrive patches it.

See `AGENTS.md` for how the code is organized and `DESIGN.md` for the look.
Monomail borrows its toolkit from Monodrive; see `NOTICE`.

## License

MIT. See `LICENSE`.
