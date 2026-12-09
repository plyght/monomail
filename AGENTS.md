# Monomail

Monomail is a native mail client for macOS and Linux, written in Rust with
GPUI and styled like Monodrive. It also runs as an MCP server, so coding
agents can do with mail whatever a person can do in the window.

## What we never compromise on

1. **Speed.** Nothing blocks the UI thread on the network or the disk. Views
   read the store through `cx.background_spawn`, long lists use
   `uniform_list`, and nothing repaints continuously.
2. **Agents are users too.** Behavior lives in `monomail_core::service::Mail`.
   The window and the MCP tools both call it; neither carries the logic.
3. **The mail is the user's.** Remote content stays hidden until asked for.
   Anything that deletes is explicit and, where the server allows it, goes
   to Trash first. Every action can be undone, and sending waits out the
   Undo Send delay.

## Ways to hurt yourself

1. **Real accounts.** Never point a test, the snapshot example or a script at
   a real mailbox. Tests use `Store::memory()` and `Mail::offline`; the
   snapshot fills a temp folder with made-up mail.
2. **The live support folder.** Only builds with `MONOMAIL_VERSION` set use
   `Monomail`; dev builds use `Monomail (Dev)`. Never delete or edit either
   while the app may be running, and set `MONOMAIL_SUPPORT_DIR` for anything
   you run by hand.
3. **Holding the store's lock.** `Mail::store()` hands out a `MutexGuard`. A
   guard made in an `if let` or `match` head lives until the block ends, so
   bind the result first, then call anything else on `Mail`.
4. **Sleeping.** `clippy.toml` forbids `thread::sleep`. Wait on a channel, a
   condition variable or GPUI's timers.
5. **Editing `vendor/`.** It is GPUI with Monodrive's patches. Patch it only
   for something Monomail needs, and say so in the file's header.

## Hit every surface

- **UI and MCP.** A new capability is a `Mail` method, with an MCP tool in
  `mcp/tools/` and a control in the window.
- **MCP contract.** Tool names, schemas and error codes are a promise to
  agents. Add, never rename or remove; `cargo test -p monomail-core mcp`
  checks them.
- **Every protocol.** IMAP, JMAP and Gmail each implement `backend::Backend`.
  A new operation needs all three, or a clear `Unsupported` error.
- **Entry points.** A command goes in `commands.rs`, which the keymap and
  menus read; add a key binding there, not in a view.
- **Reverse states.** Search needs a way to clear it, Snooze a way to wake,
  Mute a way to unmute.
- **macOS and Linux.** System calls live beside a `macos.rs` and `linux.rs`
  (`native_view`, `traffic_lights`), and the macOS web view in `web.rs`.

## Where code lives

- `crates/monomail-core`:
  - `model` holds the shared types.
  - `store` is SQLite with full-text search: messages, threads, mailboxes,
    the pending-op queue, the outbox, drafts and contacts.
  - `search` parses queries.
  - `mime` parses messages, `compose` builds them, and `html` sanitizes and
    renders them.
  - `backend/` has `imap`, `smtp`, `jmap` and `gmail`.
  - `oauth` runs the browser sign-in, and `secrets` keeps passwords and
    tokens in the keychain.
  - `actions` turns a user action into store changes and server ops, with
    their undo.
  - `sync` is the engine: a worker and a watcher per account, plus a clock
    for snoozes and scheduled sends.
  - `rules`, `calendar`, `unsubscribe` and `pgp` do what they say.
  - `service` is `Mail`, the one facade.
  - `mcp` is the MCP server.
  - `config` reads `config.lua`, the Lua settings file the app and `mm`
    share (see `docs/config.md`).
- `crates/monomail-cli` is `mm`, the command line. Each command calls
  `Mail`, and `--json` field names are a promise like the MCP contract's.
- `crates/monomail`:
  - `lib.rs` opens windows and holds `Shared`, the mail and the hub that
    passes sync's events to each window.
  - `window.rs` is the window and its state.
  - `sidebar.rs`, `list.rs`, `reader.rs`, `composer.rs` and `settings.rs`
    draw its parts.
  - `web.rs` is the macOS HTML view.
  - `commands.rs` holds the actions, keymap and menus.
  - `preferences.rs` holds the appearance and layout settings.
  - `theme.rs`, `palettes.rs`, `motion.rs`, `text_field.rs`,
    `native_view.rs` and `traffic_lights.rs` are Monodrive's toolkit, copied
    whole.

## Checking your work

Run `scripts/check` before pushing. For anything visible, run
`cargo run -p monomail --example snapshot` and look at the PNGs in
`target/snapshots` (dark) and `target/snapshots/light`. Add a picture there
when you add a state.
