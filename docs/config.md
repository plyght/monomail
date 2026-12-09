# Configuration

Monomail reads one Lua file, shared by the app and the `mm` command:

- `$MONOMAIL_CONFIG`, if it's set, or
- `config.lua` in the support folder (`mm config path` prints it).

A missing file means the defaults. A broken one is an error that names the
file and the line, such as `config.lua:12: '}' expected near 'oops'`.

```sh
mm config init     # write a commented starter file
mm config edit     # open it in your editor, then check it
mm config check    # check it without changing anything
mm config show     # print the config in effect, defaults included
```

## The file

The file returns a table. Because it's Lua, you can compute values, branch on
the machine you're on, or split the file up:

```lua
local laptop = os.getenv("HOST") == "air"

return {
  mail = {
    undo_send = 20,
  },
  app = {
    theme = "system",
    sidebar_width = laptop and 200 or 260,
    preview_lines = 1,
  },
  cli = {
    dates = "absolute",
    editor = "nvim",
  },
  aliases = {
    work = "jo@example.com",
    home = "jo@icloud.com",
  },
}
```

`require("name")` reads `name.lua` from the same folder, and
`require("parts.colors")` reads `parts/colors.lua`. Nothing outside the folder
can be required. The file runs without `io`, `dofile`, `loadfile` or
`package`; `os` keeps only `time`, `date`, `clock`, `difftime` and `getenv`.
`print` writes to stderr.

## `mail`

Mirrors the app's Settings. A key left out keeps what Settings saved; a key
set here wins over it.

| Key | Type | Meaning |
| --- | --- | --- |
| `undo_send` | 0 to 120 | Seconds Undo Send waits before a message goes; 0 sends at once. |
| `load_remote` | bool | Load remote images for every sender, not only trusted ones. |
| `threaded` | bool | One row per conversation. |
| `notify` | bool | Notify of new mail in the inbox. |

## `app`

The window's look and layout. Like `mail`, a key left out keeps the saved
preference.

| Key | Type | Meaning |
| --- | --- | --- |
| `theme` | `"system"`, `"dark"`, `"light"` | |
| `palette` | string | A palette preset, such as `"default"`. |
| `accent` | `"#rrggbb"` | Unset uses the palette's accent. |
| `hue` | 0 to 359 | |
| `saturation`, `dark_lightness`, `sidebar_opacity` | 0 to 100 | Percent. |
| `main_pane_glass` | bool | |
| `ui_scale` | 50 to 200 | Percent. |
| `sidebar_width` | 180 to 360 | Points. |
| `list_width` | 280 to 640 | Points. |
| `show_sidebar` | bool | |
| `preview_lines` | 0, 1 or 2 | Lines of each message the list shows under its subject. |
| `mark_read_on_open` | bool | Opening a conversation marks it read. |
| `advance_to_older` | bool | After archiving what's open, open the next older one. |
| `check_attachments` | bool | Ask before sending a message that mentions a missing attachment. `mm send` asks too. |

## `cli`

For `mm` alone. Flags win over these, and these over the defaults.

| Key | Default | Meaning |
| --- | --- | --- |
| `color` | `"auto"` | `"auto"` colors when stdout is a terminal, `NO_COLOR` is unset and `TERM` isn't `dumb`; or `"always"`, `"never"`. `--no-color` wins. |
| `format` | `"auto"` | `"auto"` is human in a terminal and plain when piped; or `"human"`, `"plain"`, `"json"`. `--json` and `--plain` win. |
| `page_size` | `25` | Rows `mm ls` and `mm search` show. `--limit` wins. |
| `dates` | `"relative"` | `"relative"` (`3h ago`, `Mon`), `"absolute"` (`2026-12-09 14:05`) or `"iso"`. |
| `timeout` | `60` | Seconds to wait for the server before leaving a change queued. `--timeout` wins. |
| `editor` | unset | Else `$VISUAL`, `$EDITOR`, then `vi`. |
| `pager` | unset | Else `$PAGER`, then `less -FRX`. `""` turns paging off. |

## `aliases`

Short names for accounts, to an account's id, address or label. Anywhere
`mm` takes an account (`--account`, `--from`, `mm accounts remove`), an alias
works too.

## `rules`

Optional. Rules written here don't apply until `mm rules import --config`
copies them over the app's rules, so the window's rule editor and this file
never fight. The shape is the one `mm rules export` prints:

```lua
rules = {
  {
    name = "Receipts",
    conditions = { { field = "from", test = "contains", value = "receipts@" } },
    ["then"] = { { ["do"] = "move_to", mailbox = "Receipts" } },
  },
}
```

`field` is `from`, `to`, `subject`, `body` or `list`; `test` is `contains`,
`is`, `starts_with` or `ends_with`; each action's `do` is `mark_read`, `star`,
`archive`, `trash`, `junk`, `move_to` (with `mailbox`) or `label` (with
`label`). `then` and `do` are Lua keywords, hence the brackets.

## From Rust

`monomail_core::config::Config` has `load()`, `path()`, `load_from(path)` and
`default_lua()`, and serde structs for each section. `MailConfig::apply`
lays the file's `mail` keys over saved `Settings`.
