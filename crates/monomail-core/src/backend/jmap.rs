//! Placeholder until the backend lands.
use super::{Backend, Credential, Filed, Report};
use crate::accounts::Account;
use crate::model::MessageId;
use crate::store::{Envelope, Op, Store};
use crate::{Error, ErrorCode, Result};
use std::time::Duration;

pub struct Jmap;

impl Jmap {
    pub fn connect(_account: &Account, _session_url: &str, _credential: Credential) -> Result<Jmap> {
        Err(Error::new(ErrorCode::Unsupported, "not yet"))
    }
}

impl Backend for Jmap {
    fn sync(&mut self, _: &Store) -> Result<Report> { Ok(Report::default()) }
    fn fetch(&mut self, _: &Store, _: MessageId) -> Result<()> { Ok(()) }
    fn apply(&mut self, _: &Store, _: &Op) -> Result<()> { Ok(()) }
    fn send(&mut self, _: &Store, _: &[u8], _: &Envelope) -> Result<Filed> { Ok(Filed::No) }
    fn wait(&mut self, _: Duration) -> Result<bool> { Ok(false) }
    fn labels(&self) -> bool { false }
}
