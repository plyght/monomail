//! The user's own settings, in one Lua file that the app and `mm` share:
//! `$MONOMAIL_CONFIG`, or `config.lua` in the support folder.
//!
//! The file returns a table. Lua lets people compute values (a width from
//! the screen they use most, an alias per machine), and `require` reads
//! other `.lua` files from the same folder, never from anywhere else.
//! A missing file means the defaults; a broken one is an error that names
//! the file and the line.
//!
//! `mail` and `app` override what the window's Settings saved, key by key:
//! a key left out keeps the saved value. `cli` belongs to `mm` alone.

use crate::rules::Rule;
use mlua::{Lua, LuaOptions, StdLib, Table, Value};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// The file's name in the support folder.
pub const FILE_NAME: &str = "config.lua";

/// Everything `config.lua` can say.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub mail: MailConfig,
    pub app: AppConfig,
    pub cli: CliConfig,
    /// Short names for accounts, to an account's id, address or label:
    /// `work = "jo@example.com"`, so `mm ls --account work` works.
    pub aliases: BTreeMap<String, String>,
    /// Rules that `mm rules import --config` saves over the app's rules.
    /// They don't apply until imported, so the window's rule editor and
    /// this file never fight.
    pub rules: Option<Vec<Rule>>,
}

/// Mirrors [`crate::service::Settings`]; each key set here wins over the
/// saved setting.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MailConfig {
    /// Seconds Undo Send waits; 0 sends at once.
    pub undo_send: Option<u32>,
    /// Load remote images for every sender, not only trusted ones.
    pub load_remote: Option<bool>,
    /// One row per conversation.
    pub threaded: Option<bool>,
    /// Notify of new mail in the inbox.
    pub notify: Option<bool>,
}

impl MailConfig {
    /// The saved settings with this file's keys laid over them.
    pub fn apply(&self, mut settings: crate::service::Settings) -> crate::service::Settings {
        if let Some(v) = self.undo_send {
            settings.undo_send = v;
        }
        if let Some(v) = self.load_remote {
            settings.load_remote = v;
        }
        if let Some(v) = self.threaded {
            settings.threaded = v;
        }
        if let Some(v) = self.notify {
            settings.notify = v;
        }
        settings
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    System,
    Dark,
    Light,
}

/// The window's look and layout, as its Appearance settings name them.
/// Each key set here wins over the saved preference.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub theme: Option<Theme>,
    /// A palette preset's name, such as `"default"`.
    pub palette: Option<String>,
    /// `"#rrggbb"`; unset uses the palette's accent.
    pub accent: Option<String>,
    /// 0 to 359.
    pub hue: Option<u32>,
    /// Percent.
    pub saturation: Option<u32>,
    /// Percent.
    pub dark_lightness: Option<u32>,
    /// Percent.
    pub sidebar_opacity: Option<u32>,
    pub main_pane_glass: Option<bool>,
    /// Percent, 50 to 200.
    pub ui_scale: Option<u32>,
    /// Points, 180 to 360.
    pub sidebar_width: Option<f32>,
    /// Points, 280 to 640.
    pub list_width: Option<f32>,
    pub show_sidebar: Option<bool>,
    /// Lines of each message the list shows under its subject: 0, 1 or 2.
    pub preview_lines: Option<u8>,
    /// Opening a conversation marks it read.
    pub mark_read_on_open: Option<bool>,
    /// After archiving what's open, open the next older one.
    pub advance_to_older: Option<bool>,
    /// Ask before sending a message that mentions a missing attachment.
    pub check_attachments: Option<bool>,
}

impl AppConfig {
    /// The accent as `0xrrggbb`.
    pub fn accent_rgb(&self) -> Option<u32> {
        self.accent.as_deref().and_then(parse_hex)
    }
}

/// When `mm` colors its output.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorChoice {
    /// When stdout is a terminal, `NO_COLOR` is unset and `TERM` isn't dumb.
    #[default]
    Auto,
    Always,
    Never,
}

/// How `mm` prints results when no flag says.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    /// Human in a terminal, plain when piped.
    #[default]
    Auto,
    Human,
    Plain,
    Json,
}

/// How `mm` writes dates for people.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DateStyle {
    /// `5m ago`, `yesterday`, `Mon`, `Dec 3`.
    #[default]
    Relative,
    /// `2026-12-03 14:05`, in local time.
    Absolute,
    /// RFC 3339, in UTC.
    Iso,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CliConfig {
    pub color: ColorChoice,
    pub format: Format,
    /// Rows `mm ls` and `mm search` show when `--limit` isn't given.
    pub page_size: usize,
    /// The editor for `mm send` and `mm drafts edit`; else `$VISUAL`,
    /// `$EDITOR`, then `vi`.
    pub editor: Option<String>,
    /// The pager for long messages in a terminal; else `$PAGER`, then
    /// `less -FRX`. `""` turns paging off.
    pub pager: Option<String>,
    pub dates: DateStyle,
    /// Seconds to wait for the server before leaving a change queued.
    pub timeout: u64,
}

impl Default for CliConfig {
    fn default() -> Self {
        CliConfig {
            color: ColorChoice::Auto,
            format: Format::Auto,
            page_size: 25,
            editor: None,
            pager: None,
            dates: DateStyle::Relative,
            timeout: 60,
        }
    }
}

/// A config file that couldn't be read, with where it went wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct ConfigError {
    pub path: PathBuf,
    /// The line in `path` (or in a file it required), when known.
    pub line: Option<u32>,
    pub message: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "{}:{line}: {}", self.path.display(), self.message),
            None => write!(f, "{}: {}", self.path.display(), self.message),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for crate::Error {
    fn from(e: ConfigError) -> crate::Error {
        crate::Error::invalid(e.to_string())
    }
}

impl Config {
    /// Where the file is: `$MONOMAIL_CONFIG`, else `config.lua` in the
    /// support folder.
    pub fn path() -> Option<PathBuf> {
        path_from(std::env::var_os("MONOMAIL_CONFIG"), crate::support_dir())
    }

    /// Reads the file at [`Config::path`]; the defaults if there's none.
    pub fn load() -> Result<Config, ConfigError> {
        match Config::path() {
            Some(path) => Config::load_from(&path),
            None => Ok(Config::default()),
        }
    }

    /// Reads the file at `path`; the defaults if there's none.
    pub fn load_from(path: &Path) -> Result<Config, ConfigError> {
        let source = match std::fs::read_to_string(path) {
            Ok(source) => source,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => {
                return Err(ConfigError {
                    path: path.to_path_buf(),
                    line: None,
                    message: format!("can't read it: {e}"),
                });
            }
        };
        Config::from_lua(&source, path)
    }

    /// Runs `source` as if it were the file at `path`, whose folder
    /// `require` may read from.
    pub fn from_lua(source: &str, path: &Path) -> Result<Config, ConfigError> {
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        let fail = |e: mlua::Error| lua_error(path, &e);
        let lua = sandbox(&dir).map_err(fail)?;
        let value: Value = lua
            .load(source)
            .set_name(format!("@{}", path.display()))
            .eval()
            .map_err(fail)?;
        let table = match value {
            Value::Table(table) => table,
            Value::Nil => {
                return Err(ConfigError {
                    path: path.to_path_buf(),
                    line: None,
                    message: "it returned nothing; end it with `return { ... }`".into(),
                });
            }
            other => {
                return Err(ConfigError {
                    path: path.to_path_buf(),
                    line: None,
                    message: format!("it returned a {}, not a table", other.type_name()),
                });
            }
        };
        let config: Config =
            serde_path_to_error::deserialize(mlua::serde::Deserializer::new(Value::Table(table)))
                .map_err(|e| {
                let at = e.path().to_string();
                let inner = e.into_inner().to_string();
                ConfigError {
                    path: path.to_path_buf(),
                    line: None,
                    message: if at == "." {
                        inner
                    } else {
                        format!("{at}: {inner}")
                    },
                }
            })?;
        config.check().map_err(|message| ConfigError {
            path: path.to_path_buf(),
            line: None,
            message,
        })?;
        Ok(config)
    }

    /// Values that parse but make no sense, in a sentence.
    fn check(&self) -> Result<(), String> {
        fn range<T: PartialOrd + fmt::Display + Copy>(
            key: &str,
            value: Option<T>,
            low: T,
            high: T,
        ) -> Result<(), String> {
            match value {
                Some(v) if v < low || v > high => {
                    Err(format!("{key}: {v} is out of range; use {low} to {high}"))
                }
                _ => Ok(()),
            }
        }
        let app = &self.app;
        range("mail.undo_send", self.mail.undo_send, 0, 120)?;
        range("app.hue", app.hue, 0, 359)?;
        range("app.saturation", app.saturation, 0, 100)?;
        range("app.dark_lightness", app.dark_lightness, 0, 100)?;
        range("app.sidebar_opacity", app.sidebar_opacity, 0, 100)?;
        range("app.ui_scale", app.ui_scale, 50, 200)?;
        range("app.sidebar_width", app.sidebar_width, 180.0, 360.0)?;
        range("app.list_width", app.list_width, 280.0, 640.0)?;
        range("app.preview_lines", app.preview_lines, 0, 2)?;
        range("cli.page_size", Some(self.cli.page_size), 1, 1000)?;
        range("cli.timeout", Some(self.cli.timeout), 1, 3600)?;
        if let Some(accent) = &app.accent
            && parse_hex(accent).is_none()
        {
            return Err(format!(
                "app.accent: \"{accent}\" isn't a color; write it as \"#rrggbb\""
            ));
        }
        for (alias, target) in &self.aliases {
            if alias.trim().is_empty() || target.trim().is_empty() {
                return Err("aliases: names and accounts can't be empty".into());
            }
        }
        Ok(())
    }

    /// A commented starter file, as `mm config init` writes it. Every value
    /// in it is the default, or commented out.
    pub fn default_lua() -> &'static str {
        DEFAULT_LUA
    }
}

/// Where the config is, given `$MONOMAIL_CONFIG` and the support folder.
pub fn path_from(env: Option<OsString>, support: Option<PathBuf>) -> Option<PathBuf> {
    match env.filter(|v| !v.is_empty()) {
        Some(path) => Some(PathBuf::from(path)),
        None => support.map(|dir| dir.join(FILE_NAME)),
    }
}

fn parse_hex(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// A Lua with the libraries that compute values and none that reach the
/// disk, the network or other programs. `print` writes to stderr, since
/// stdout may be the MCP protocol, and `require` reads only `dir`.
fn sandbox(dir: &Path) -> mlua::Result<Lua> {
    let lua = Lua::new_with(
        StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8 | StdLib::OS,
        LuaOptions::default(),
    )?;
    let globals = lua.globals();
    for unsafe_global in ["dofile", "loadfile", "collectgarbage"] {
        globals.set(unsafe_global, Value::Nil)?;
    }
    // os keeps what tells the time and reads the environment.
    let os: Table = globals.get("os")?;
    let safe_os = lua.create_table()?;
    for name in ["time", "date", "clock", "getenv", "difftime"] {
        safe_os.set(name, os.get::<Value>(name)?)?;
    }
    globals.set("os", safe_os)?;
    globals.set(
        "print",
        lua.create_function(|_, args: mlua::Variadic<Value>| {
            let words: Vec<String> = args
                .iter()
                .map(|v| v.to_string().unwrap_or_else(|_| v.type_name().to_string()))
                .collect();
            eprintln!("{}", words.join("\t"));
            Ok(())
        })?,
    )?;
    let loaded = lua.create_table()?;
    let root = dir.to_path_buf();
    globals.set(
        "require",
        lua.create_function(move |lua, name: String| {
            if let Some(found) = loaded.get::<Option<Value>>(name.as_str())? {
                if found == Value::Boolean(false) {
                    return Err(mlua::Error::runtime(format!(
                        "\"{name}\" requires itself, by way of other files"
                    )));
                }
                return Ok(found);
            }
            let path = module_path(&root, &name).map_err(mlua::Error::runtime)?;
            let source = std::fs::read_to_string(&path).map_err(|e| {
                mlua::Error::runtime(format!("can't require \"{name}\": {}: {e}", path.display()))
            })?;
            loaded.set(name.as_str(), false)?;
            let value: Value = lua
                .load(source)
                .set_name(format!("@{}", path.display()))
                .eval()?;
            // As Lua's own require: a module that returns nothing is true.
            let value = if value.is_nil() {
                Value::Boolean(true)
            } else {
                value
            };
            loaded.set(name.as_str(), value.clone())?;
            Ok(value)
        })?,
    )?;
    Ok(lua)
}

/// `"theme"` → `dir/theme.lua`, `"parts.colors"` → `dir/parts/colors.lua`,
/// refusing anything that would leave `dir`.
fn module_path(dir: &Path, name: &str) -> Result<PathBuf, String> {
    let valid = !name.is_empty()
        && name.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        });
    if !valid {
        return Err(format!(
            "can't require \"{name}\": only files beside the config, named like \"colors\" or \"parts.colors\""
        ));
    }
    let relative: PathBuf = name.split('.').collect::<PathBuf>().with_extension("lua");
    if relative
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!(
            "can't require \"{name}\": it leaves the config folder"
        ));
    }
    let path = dir.join(&relative);
    // A link inside the folder mustn't lead out of it either.
    if let (Ok(real), Ok(root)) = (path.canonicalize(), dir.canonicalize())
        && !real.starts_with(&root)
    {
        return Err(format!(
            "can't require \"{name}\": it leaves the config folder"
        ));
    }
    Ok(path)
}

/// A Lua error as a line in a file, without Lua's traceback.
fn lua_error(path: &Path, error: &mlua::Error) -> ConfigError {
    let mut root = error;
    while let mlua::Error::CallbackError { cause, .. } = root {
        root = cause;
    }
    let text = match root {
        mlua::Error::SyntaxError { message, .. } => message.clone(),
        mlua::Error::RuntimeError(message) => message.clone(),
        other => other.to_string(),
    };
    let text = text
        .split("\nstack traceback:")
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    // Lua writes `file:line: message`; the file may be one it required.
    let mut found = (path.to_path_buf(), None, text.clone());
    for (at, _) in text.match_indices(".lua:") {
        let head = &text[..at + 4];
        let start = head
            .rfind(|c: char| c.is_whitespace() || c == '"')
            .map_or(0, |i| i + 1);
        let rest = &text[at + 5..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(line) = digits.parse::<u32>()
            && rest[digits.len()..].starts_with(':')
        {
            let message = rest[digits.len() + 1..].trim().to_string();
            found = (PathBuf::from(&head[start..]), Some(line), message);
            break;
        }
    }
    let (path, line, message) = found;
    ConfigError {
        path,
        line,
        message,
    }
}

const DEFAULT_LUA: &str = r##"-- Monomail's configuration, shared by the app and the `mm` command.
--
-- This is Lua: compute values, branch on os.getenv("HOST"), or split it
-- up with require("colors"), which reads colors.lua from this folder.
-- Check it with `mm config check`. See docs/config.md for every key.
--
-- In `mail` and `app`, a key that's left out (or commented out) keeps
-- what the window's Settings saved; a key set here wins.

local config = {}

config.mail = {
  -- undo_send = 10,        -- seconds Undo Send waits; 0 sends at once
  -- load_remote = false,   -- load remote images for every sender
  -- threaded = true,       -- one row per conversation
  -- notify = true,         -- notify of new mail in the inbox
}

config.app = {
  -- theme = "system",      -- "system", "dark" or "light"
  -- palette = "default",
  -- accent = "#5b8def",    -- unset uses the palette's accent
  -- ui_scale = 100,        -- percent, 50 to 200
  -- sidebar_width = 228,   -- 180 to 360
  -- list_width = 380,      -- 280 to 640
  -- show_sidebar = true,
  -- preview_lines = 2,     -- 0, 1 or 2
  -- mark_read_on_open = true,
  -- advance_to_older = true,
  -- check_attachments = true,
}

config.cli = {
  color = "auto",           -- "auto", "always" or "never"
  format = "auto",          -- "auto" (human in a terminal, plain when piped), "human", "plain" or "json"
  page_size = 25,           -- rows `mm ls` and `mm search` show
  dates = "relative",       -- "relative", "absolute" or "iso"
  timeout = 60,             -- seconds to wait for the server
  -- editor = "nvim",       -- else $VISUAL, $EDITOR, then vi
  -- pager = "less -FRX",   -- else $PAGER; "" turns paging off
}

-- Short names for accounts, by id, address or label.
config.aliases = {
  -- work = "jo@example.com",
}

return config
"##;

#[cfg(test)]
mod tests {
    use super::*;

    fn run(source: &str) -> Result<Config, ConfigError> {
        Config::from_lua(source, Path::new("/nowhere/config.lua"))
    }

    #[test]
    fn a_missing_file_is_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::load_from(&dir.path().join("config.lua")).unwrap();
        assert_eq!(config, Config::default());
        assert_eq!(config.cli.page_size, 25);
    }

    #[test]
    fn the_starter_file_is_the_defaults() {
        assert_eq!(run(Config::default_lua()).unwrap(), Config::default());
    }

    #[test]
    fn values_can_be_computed() {
        let config = run(r##"
            local wide = 200 + 40
            return {
              app = { theme = "light", sidebar_width = wide, accent = "#FF8800", preview_lines = 1 },
              mail = { undo_send = 5 * 2, threaded = false },
              cli = { color = "never", format = "json", dates = "iso", page_size = 10 },
              aliases = { work = "jo@example.com" },
            }
        "##)
        .unwrap();
        assert_eq!(config.app.theme, Some(Theme::Light));
        assert_eq!(config.app.sidebar_width, Some(240.0));
        assert_eq!(config.app.accent_rgb(), Some(0xff8800));
        assert_eq!(config.mail.undo_send, Some(10));
        assert_eq!(config.cli.format, Format::Json);
        assert_eq!(config.aliases["work"], "jo@example.com");
        let settings = config.mail.apply(crate::service::Settings::default());
        assert_eq!(settings.undo_send, 10);
        assert!(!settings.threaded);
        assert!(settings.notify);
    }

    #[test]
    fn a_syntax_error_names_the_file_and_line() {
        let e = run("return {\n  cli = { color = 'never' \n  oops\n}").unwrap_err();
        assert_eq!(e.path, Path::new("/nowhere/config.lua"));
        assert!(e.line.is_some(), "{e}");
        assert!(e.to_string().starts_with("/nowhere/config.lua:"), "{e}");
    }

    #[test]
    fn a_runtime_error_names_the_line() {
        let e = run("local x = nil\n\nreturn { cli = { page_size = x.y } }").unwrap_err();
        assert_eq!(e.line, Some(3), "{e}");
        assert!(!e.message.contains("traceback"), "{e}");
    }

    #[test]
    fn wrong_values_name_their_key() {
        let e = run(r#"return { app = { theme = "blue" } }"#).unwrap_err();
        assert!(e.message.contains("app.theme"), "{e}");
        let e = run(r#"return { cli = { colour = "never" } }"#).unwrap_err();
        assert!(e.message.contains("colour"), "{e}");
        let e = run(r#"return { app = { list_width = 9000 } }"#).unwrap_err();
        assert!(e.message.contains("app.list_width"), "{e}");
        let e = run(r##"return { app = { accent = "#12" } }"##).unwrap_err();
        assert!(e.message.contains("app.accent"), "{e}");
        let e = run("return 3").unwrap_err();
        assert!(e.message.contains("not a table"), "{e}");
        let e = run("local x = {}").unwrap_err();
        assert!(e.message.contains("return"), "{e}");
    }

    #[test]
    fn require_reads_files_beside_the_config_and_nowhere_else() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("parts")).unwrap();
        std::fs::write(
            dir.path().join("parts/look.lua"),
            "return { theme = 'dark' }",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("config.lua"),
            "local look = require('parts.look')\nassert(require('parts.look') == look)\nreturn { app = look }",
        )
        .unwrap();
        let config = Config::load_from(&dir.path().join("config.lua")).unwrap();
        assert_eq!(config.app.theme, Some(Theme::Dark));

        for bad in ["../secret", "/etc/passwd", "a..b", ""] {
            std::fs::write(
                dir.path().join("config.lua"),
                format!("return require({bad:?})"),
            )
            .unwrap();
            let e = Config::load_from(&dir.path().join("config.lua")).unwrap_err();
            assert!(e.message.contains("can't require"), "{bad}: {e}");
        }
    }

    #[test]
    fn an_error_in_a_required_file_names_that_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bad.lua"), "\n\nerror('nope')").unwrap();
        std::fs::write(dir.path().join("config.lua"), "return require('bad')").unwrap();
        let e = Config::load_from(&dir.path().join("config.lua")).unwrap_err();
        assert!(e.path.ends_with("bad.lua"), "{e}");
        assert_eq!(e.line, Some(3), "{e}");
    }

    #[test]
    fn the_sandbox_has_no_files_or_programs() {
        for code in [
            "return io.open('/etc/passwd')",
            "return os.execute('true')",
            "return dofile('/etc/passwd')",
            "return package.loadlib('x', 'y')",
        ] {
            assert!(run(code).is_err(), "{code}");
        }
        assert!(run("local t = os.time() return { cli = {} }").is_ok());
    }

    #[test]
    fn the_path_comes_from_the_environment_or_the_support_folder() {
        assert_eq!(
            path_from(Some("/x/my.lua".into()), Some("/support".into())),
            Some(PathBuf::from("/x/my.lua"))
        );
        assert_eq!(
            path_from(None, Some("/support".into())),
            Some(PathBuf::from("/support/config.lua"))
        );
        assert_eq!(
            path_from(Some("".into()), Some("/support".into())),
            Some(PathBuf::from("/support/config.lua"))
        );
    }
}
