//! What a mail server is to the rest of Monomail. Each backend writes what it
//! finds straight into the [`Store`], since each syncs in its own way: IMAP by
//! folder and UID, JMAP by state strings, Gmail by history id, and Proton's
//! API (experimental) by event id.

pub mod gmail;
pub mod imap;
pub mod jmap;
pub mod proton;
pub mod smtp;

use crate::accounts::{Account, Auth, Protocol};
use crate::model::MessageId;
use crate::secrets::{self, Secrets};
use crate::store::{Envelope, Op, Store};
use crate::{Error, ErrorCode, Result};
use std::time::Duration;

/// What a sync found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Report {
    /// Messages that arrived since the last sync, for notifications and rules.
    pub new: Vec<MessageId>,
}

/// Whether the server filed the sent message in Sent itself, as Gmail and
/// JMAP's submission do; otherwise Monomail appends a copy there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Filed {
    ByServer,
    No,
}

pub trait Backend: Send {
    /// Brings the store up to date: mailboxes, new messages, changed flags and
    /// messages gone from the server. `progress` runs whenever part of it is
    /// in the store, so the window can show a folder before the rest arrive.
    fn sync(&mut self, store: &Store, progress: &mut dyn FnMut()) -> Result<Report>;

    /// Fetches a message's whole body into the store.
    fn fetch(&mut self, store: &Store, message: MessageId) -> Result<()>;

    /// Makes a queued change on the server, and records in the store any id
    /// the server gave the message for it.
    fn apply(&mut self, store: &Store, op: &Op) -> Result<()>;

    /// Sends a finished message.
    fn send(&mut self, store: &Store, raw: &[u8], envelope: &Envelope) -> Result<Filed>;

    /// Blocks until the server says something changed, or `timeout` passes;
    /// true when something changed. Polling backends return false at once
    /// after waiting out `timeout`'s share of their interval.
    fn wait(&mut self, timeout: Duration) -> Result<bool>;

    /// Whether a message can be in several mailboxes at once, as with
    /// Gmail's labels and JMAP's mailboxes.
    fn labels(&self) -> bool;
}

/// What a backend signs in with.
#[derive(Clone)]
pub enum Credential {
    Password(String),
    /// An OAuth access token, fresh for this connection.
    Bearer(String),
}

/// The account's credential, refreshing an OAuth token first.
pub fn credential(account: &Account, secrets: &Secrets) -> Result<Credential> {
    match account.auth {
        Auth::Password => secrets
            .get(&account.id, secrets::Kind::Password)
            .map(Credential::Password)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Auth,
                    format!("No password saved for {}.", account.email),
                )
            }),
        Auth::OAuth(provider) => {
            let refresh = secrets
                .get(&account.id, secrets::Kind::RefreshToken)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::Auth,
                        format!("Sign in to {} again.", account.email),
                    )
                })?;
            crate::oauth::access_token(provider, &refresh).map(Credential::Bearer)
        }
    }
}

/// Connects to the account's server.
pub fn connect(account: &Account, secrets: &Secrets) -> Result<Box<dyn Backend>> {
    // Proton keeps its own session, refreshed as it goes.
    if let Protocol::ProtonApi { .. } = account.protocol {
        return proton::connect(account, secrets);
    }
    let credential = credential(account, secrets)?;
    Ok(match &account.protocol {
        Protocol::Imap { .. } => {
            let mut imap = imap::Imap::connect(account, credential)?;
            imap.smtp_credential = secrets
                .get(&account.id, secrets::Kind::SmtpPassword)
                .map(Credential::Password);
            Box::new(imap)
        }
        Protocol::Jmap { session_url } => {
            Box::new(jmap::Jmap::connect(account, session_url, credential)?)
        }
        Protocol::Gmail => Box::new(gmail::Gmail::connect(account, credential)?),
        Protocol::ProtonApi { .. } => return proton::connect(account, secrets),
    })
}

/// How many messages a mailbox's first sync reads, newest first. Older ones
/// arrive as the user scrolls or searches the server.
pub const FIRST_SYNC: usize = 1000;
/// How many of the newest messages arrive with their bodies; the rest fetch
/// when opened, or in the background.
pub const BODIES_UP_FRONT: usize = 100;

pub(crate) fn network(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Network, e.to_string())
}

pub(crate) fn server(e: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Server, e.to_string())
}

/// A small HTTP client for the HTTP backends and OAuth, with timeouts.
pub(crate) fn http() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .http_status_as_error(false)
        .user_agent(format!("Monomail/{}", crate::VERSION))
        .build()
        .into()
}
