//! Monomail's services, without any UI: accounts, the local store, the
//! backends that sync it (IMAP and SMTP, JMAP, Gmail's API), and the MCP
//! server. The window and the MCP tools both call [`service::Mail`].

pub mod accounts;
// pub mod actions;
pub mod backend;
pub mod calendar;
// pub mod compose;
pub mod html;
// pub mod mcp;
pub mod mime;
pub mod model;
pub mod oauth;
// pub mod pgp;
// pub mod rules;
pub mod search;
pub mod secrets;
// pub mod service;
pub mod store;
// pub mod sync;
// pub mod unsubscribe;

use std::path::{Path, PathBuf};

pub const VERSION: &str = match option_env!("MONOMAIL_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// A build without `MONOMAIL_VERSION` keeps its data apart from the
/// installed app's, so working on Monomail never touches the user's mail.
pub const DEV: bool = option_env!("MONOMAIL_VERSION").is_none();

/// Where the app keeps its store, accounts and settings.
pub fn support_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("MONOMAIL_SUPPORT_DIR") {
        return Some(dir.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let name = if DEV { "Monomail (Dev)" } else { "Monomail" };
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support").join(name))
    } else {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"));
        Some(data.join(if DEV { "monomail-dev" } else { "monomail" }))
    }
}

/// Writes `bytes` beside `path` and renames it over, so a crash never
/// leaves half a file.
pub fn write_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

/// Seconds since the epoch.
pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// The error every service returns: a sentence for a person, with a code
/// for agents.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    NotFound,
    Auth,
    Network,
    Server,
    Invalid,
    Store,
    Unsupported,
}

impl ErrorCode {
    pub fn name(self) -> &'static str {
        match self {
            ErrorCode::NotFound => "not_found",
            ErrorCode::Auth => "auth",
            ErrorCode::Network => "network",
            ErrorCode::Server => "server",
            ErrorCode::Invalid => "invalid",
            ErrorCode::Store => "store",
            ErrorCode::Unsupported => "unsupported",
        }
    }
}

impl Error {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Error {
        Error {
            code,
            message: message.into(),
        }
    }

    pub fn not_found(what: impl Into<String>) -> Error {
        Error::new(ErrorCode::NotFound, what)
    }

    pub fn invalid(what: impl Into<String>) -> Error {
        Error::new(ErrorCode::Invalid, what)
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        match e {
            rusqlite::Error::QueryReturnedNoRows => Error::not_found("no such message"),
            e => Error::new(ErrorCode::Store, e.to_string()),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::new(ErrorCode::Network, e.to_string())
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
