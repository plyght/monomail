//! What can go wrong, in a sentence for a person, a code for an agent and
//! an exit status for a script.

use monomail_core::{Error, ErrorCode};
use std::fmt;

/// Why a command failed. Each has its own exit status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Anything else: the server or the store said no. Exit 1.
    Failed,
    /// The command line was wrong. Exit 2.
    Usage,
    /// No such message, mailbox, account, draft or file. Exit 3.
    NotFound,
    /// The server refused the password or token. Exit 4.
    Auth,
    /// The server couldn't be reached in time; the change stays queued. Exit 5.
    Unreachable,
    /// The account's server can't do it. Exit 6.
    Unsupported,
    /// The user said no at a prompt, or a prompt was needed and `--force`
    /// or a terminal wasn't there. Exit 7.
    Declined,
    /// Ctrl-C. Exit 130.
    Interrupted,
}

impl Kind {
    pub fn exit_code(self) -> i32 {
        match self {
            Kind::Failed => 1,
            Kind::Usage => 2,
            Kind::NotFound => 3,
            Kind::Auth => 4,
            Kind::Unreachable => 5,
            Kind::Unsupported => 6,
            Kind::Declined => 7,
            Kind::Interrupted => 130,
        }
    }

    /// The stable name `--json` errors carry.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Failed => "failed",
            Kind::Usage => "usage",
            Kind::NotFound => "not_found",
            Kind::Auth => "auth_required",
            Kind::Unreachable => "unreachable",
            Kind::Unsupported => "unsupported",
            Kind::Declined => "declined",
            Kind::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CliError {
    pub kind: Kind,
    pub message: String,
    /// What to do next, as a command where there is one.
    pub hint: Option<String>,
}

impl CliError {
    pub fn new(kind: Kind, message: impl Into<String>) -> CliError {
        CliError {
            kind,
            message: message.into(),
            hint: None,
        }
    }

    pub fn usage(message: impl Into<String>) -> CliError {
        CliError::new(Kind::Usage, message)
    }

    pub fn not_found(message: impl Into<String>) -> CliError {
        CliError::new(Kind::NotFound, message)
    }

    pub fn failed(message: impl Into<String>) -> CliError {
        CliError::new(Kind::Failed, message)
    }

    pub fn hint(mut self, hint: impl Into<String>) -> CliError {
        self.hint = Some(hint.into());
        self
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<Error> for CliError {
    fn from(e: Error) -> CliError {
        let kind = match e.code {
            ErrorCode::NotFound => Kind::NotFound,
            ErrorCode::Auth => Kind::Auth,
            ErrorCode::Network => Kind::Unreachable,
            ErrorCode::Invalid => Kind::Usage,
            ErrorCode::Unsupported => Kind::Unsupported,
            ErrorCode::Server | ErrorCode::Store => Kind::Failed,
        };
        let mut error = CliError::new(kind, sentence(&e.message));
        error.hint = match kind {
            Kind::Auth => {
                Some("Sign in again in Monomail's Settings, or `mm accounts add` it again.".into())
            }
            Kind::Unreachable => Some(
                "Check the connection, then try again; `mm sync` retries what's queued.".into(),
            ),
            _ => None,
        };
        error
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> CliError {
        match e.kind() {
            std::io::ErrorKind::NotFound => CliError::not_found(sentence(&e.to_string())),
            _ => CliError::failed(sentence(&e.to_string())),
        }
    }
}

impl From<monomail_core::config::ConfigError> for CliError {
    fn from(e: monomail_core::config::ConfigError) -> CliError {
        CliError::usage(format!("Your config has a problem: {e}"))
            .hint("Fix it, then check it with `mm config check`.")
    }
}

/// Starts with a capital and ends with a stop, as the core's errors mostly do.
fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return "Something went wrong.".into(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

pub type Result<T, E = CliError> = std::result::Result<T, E>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_errors_keep_their_kind() {
        let e: CliError = Error::not_found("no such message").into();
        assert_eq!(e.kind, Kind::NotFound);
        assert_eq!(e.message, "No such message.");
        assert_eq!(e.kind.exit_code(), 3);
        let e: CliError = Error::new(ErrorCode::Auth, "The server refused the password.").into();
        assert_eq!(e.kind.exit_code(), 4);
        assert!(e.hint.is_some());
    }
}
