//! Proton Mail's own API, without Proton Mail Bridge. Experimental: Bridge
//! stays the recommended way to use Proton.
//!
//! Proton keeps mail end-to-end encrypted, so this backend signs in with
//! SRP, unlocks the account's keys with the mailbox password, and decrypts
//! each message into RFC 822 bytes for the store. Mailboxes are labels, as
//! with Gmail: system ones (Inbox, Sent…), folders, and labels proper.
//! Syncs follow Proton's event stream.

pub mod api;
pub mod crypto;
mod message;

use self::api::{Api, Method, Tokens, Verification};
use self::crypto::{ApiAddress, Keyring};
use self::message::ApiMessage;
use super::{BODIES_UP_FRONT, Backend, FIRST_SYNC, Filed, Report};
use crate::accounts::{Account, Protocol};
use crate::mime;
use crate::model::{AccountId, Flags, MailboxId, MessageId, Role};
use crate::secrets::{self, Secrets};
use crate::store::{Envelope, Incoming, Op, RemoteMailbox, Store};
use crate::{Error, ErrorCode, Result};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use proton_crypto_account::keys::LockedKey;
use proton_crypto_account::proton_crypto::crypto::PGPProviderSync;
use proton_crypto_account::salts::{KeySecret, Salt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::mpsc;
use std::time::Duration;

// Proton's system labels.
const INBOX: &str = "0";
const ALL_DRAFTS: &str = "1";
const ALL_SENT: &str = "2";
const TRASH: &str = "3";
const SPAM: &str = "4";
const ALL_MAIL: &str = "5";
const ARCHIVE: &str = "6";
const SENT: &str = "7";
const DRAFTS: &str = "8";
const STARRED: &str = "10";

/// The most a listing returns at once.
const PAGE: usize = 150;
/// How long `wait` waits between looks at the event stream.
const POLL: Duration = Duration::from_secs(60);
/// A new folder's color, which Proton requires.
const COLOR: &str = "#8080FF";

/// What signing in to Proton takes beyond the address.
#[derive(Clone, Default)]
pub struct SignIn {
    pub password: String,
    /// The second password, for an account in two-password mode.
    pub mailbox_password: Option<String>,
    /// A code from an authenticator app, for an account with 2FA.
    pub totp: Option<String>,
    /// The link of a human check finished in a browser, to try again with.
    pub verified: Option<String>,
}

impl std::fmt::Debug for SignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignIn([hidden])")
    }
}

const NEEDS_MAILBOX_PASSWORD: &str = "This Proton account has a second password for its \
                                      mailbox. Type it too, then try again.";

/// What a failed sign-in wants from the person before trying again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// A code from their authenticator app.
    Code,
    /// The second, mailbox password.
    MailboxPassword,
    /// The human check at this link, done in a browser.
    HumanCheck(String),
}

impl Wanted {
    pub fn of(error: &Error) -> Option<Wanted> {
        if let Some(link) = api::verification_url(error) {
            return Some(Wanted::HumanCheck(link));
        }
        match error.message.as_str() {
            api::NEEDS_CODE => Some(Wanted::Code),
            NEEDS_MAILBOX_PASSWORD => Some(Wanted::MailboxPassword),
            _ => None,
        }
    }
}

fn base(account: &Account) -> Option<&str> {
    match &account.protocol {
        Protocol::ProtonApi { api } => api.as_deref(),
        _ => None,
    }
}

/// A client for the account that saves refreshed sessions to `secrets`.
fn client(account: &Account, secrets: &Secrets) -> Api {
    let mut api = Api::new(base(account), &session_key(account));
    let (id, secrets) = (account.id.clone(), secrets.clone());
    api.on_refresh(move |tokens| save_session(&secrets, &id, tokens));
    api
}

/// Sessions are shared per account and server.
fn session_key(account: &Account) -> String {
    format!("{}@{}", account.id, base(account).unwrap_or(api::API))
}

fn save_session(secrets: &Secrets, id: &AccountId, tokens: &Tokens) {
    let saved = secrets
        .set(id, secrets::Kind::SessionUid, &tokens.uid)
        .and_then(|()| secrets.set(id, secrets::Kind::RefreshToken, &tokens.refresh));
    if let Err(e) = saved {
        eprintln!("monomail: {id}: couldn't keep the Proton session: {e}");
    }
}

/// Signs in to Proton, checks the mail keys unlock, and keeps what the
/// account needs from now on in `secrets`. Nothing is kept if it fails.
pub fn sign_in(account: &Account, secrets: &Secrets, form: &SignIn) -> Result<()> {
    let mut api = client(account, secrets);
    api.with_verification(form.verified.as_deref().and_then(Verification::from_url));
    let signed = api.sign_in(&account.email, &form.password, form.totp.as_deref())?;
    api.with_verification(None);
    let mailbox_password = if signed.two_passwords {
        match form.mailbox_password.as_deref().filter(|p| !p.is_empty()) {
            Some(password) => password,
            None => {
                api.sign_out();
                return Err(Error::new(ErrorCode::Auth, NEEDS_MAILBOX_PASSWORD));
            }
        }
    } else {
        form.password.as_str()
    };
    let unlocked = load_keys(&api, mailbox_password).and_then(|(user, addresses, passphrase)| {
        let pgp = proton_crypto_account::proton_crypto::new_pgp_provider();
        Keyring::unlock(pgp, user, addresses, &passphrase).map(|_| passphrase)
    });
    let passphrase = match unlocked {
        Ok(passphrase) => passphrase,
        Err(e) => {
            api.sign_out();
            return Err(e);
        }
    };
    let id = &account.id;
    let keep = |kind, value: &str| {
        secrets
            .set(id, kind, value)
            .map_err(|e| Error::new(ErrorCode::Store, format!("Couldn't save the password: {e}")))
    };
    let kept = keep(secrets::Kind::Password, &form.password)
        .and_then(|()| {
            if signed.two_passwords {
                keep(secrets::Kind::MailboxPassword, mailbox_password)
            } else {
                Ok(())
            }
        })
        .and_then(|()| {
            keep(
                secrets::Kind::KeyPassphrase,
                &String::from_utf8_lossy(passphrase.as_bytes()),
            )
        });
    if let Err(e) = kept {
        api.sign_out();
        secrets.forget(id);
        return Err(e);
    }
    match api.tokens() {
        Some(tokens) => save_session(secrets, id, &tokens),
        None => return Err(Error::new(ErrorCode::Auth, "Proton gave no session.")),
    }
    Ok(())
}

/// The user's keys, the addresses with theirs, and the passphrase that
/// unlocks them, read fresh from the API.
fn load_keys(
    api: &Api,
    mailbox_password: &str,
) -> Result<(Vec<LockedKey>, Vec<ApiAddress>, KeySecret)> {
    let user: UserReply = api.json(Method::Get, "/core/v4/users", None)?;
    let addresses: AddressesReply = api.json(Method::Get, "/core/v4/addresses", None)?;
    let salts: SaltsReply = api.json(Method::Get, "/core/v4/keys/salts", None)?;
    let passphrase = crypto::key_passphrase(salts.key_salts, &user.user.keys, mailbox_password)?;
    Ok((user.user.keys, addresses.addresses, passphrase))
}

/// Connects to the account, resuming its saved session.
pub fn connect(account: &Account, secrets: &Secrets) -> Result<Box<dyn Backend>> {
    let pgp = proton_crypto_account::proton_crypto::new_pgp_provider();
    Ok(Box::new(Proton::connect(account, secrets, pgp)?))
}

pub struct Proton<P: PGPProviderSync> {
    account: AccountId,
    email: String,
    api: Api,
    secrets: Secrets,
    pgp: P,
    keyring: Option<Keyring<P>>,
    /// The latest event `wait` has seen.
    watched: Option<String>,
}

impl<P: PGPProviderSync> Proton<P> {
    pub fn connect(account: &Account, secrets: &Secrets, pgp: P) -> Result<Proton<P>> {
        let api = client(account, secrets);
        if api.tokens().is_none() {
            let saved = secrets
                .get(&account.id, secrets::Kind::SessionUid)
                .zip(secrets.get(&account.id, secrets::Kind::RefreshToken));
            let resumed = match saved {
                Some((uid, refresh)) => match api.refresh(&Tokens {
                    uid,
                    access: String::new(),
                    refresh,
                }) {
                    Ok(tokens) => Some(tokens),
                    Err(e) if e.code == ErrorCode::Auth => None,
                    Err(e) => return Err(e),
                },
                None => None,
            };
            match resumed {
                Some(tokens) => {
                    save_session(secrets, &account.id, &tokens);
                    api.set_tokens(Some(tokens));
                }
                // The session ended: sign in again with the saved password,
                // which works unless the account needs a second factor.
                None => {
                    let password = secrets
                        .get(&account.id, secrets::Kind::Password)
                        .ok_or_else(|| {
                            Error::new(
                                ErrorCode::Auth,
                                format!("Sign in to {} again in Settings.", account.email),
                            )
                        })?;
                    api.sign_in(&account.email, &password, None)
                        .map_err(|e| match e.code {
                            ErrorCode::Auth if api::verification_url(&e).is_none() => Error::new(
                                ErrorCode::Auth,
                                format!(
                                    "Proton ended the session for {}. Sign in again in \
                                     Settings. ({})",
                                    account.email, e.message
                                ),
                            ),
                            _ => e,
                        })?;
                    if let Some(tokens) = api.tokens() {
                        save_session(secrets, &account.id, &tokens);
                    }
                }
            }
        }
        Ok(Proton {
            account: account.id.clone(),
            email: account.email.clone(),
            api,
            secrets: secrets.clone(),
            pgp,
            keyring: None,
            watched: None,
        })
    }

    /// Unlocks the keys, once per connection.
    fn unlock(&mut self) -> Result<&Keyring<P>> {
        if self.keyring.is_none() {
            let get = |kind| self.secrets.get(&self.account, kind);
            let user: UserReply = self.api.json(Method::Get, "/core/v4/users", None)?;
            let addresses: AddressesReply =
                self.api.json(Method::Get, "/core/v4/addresses", None)?;
            let passphrase = match get(secrets::Kind::KeyPassphrase) {
                Some(saved) => KeySecret::new(saved.into_bytes()),
                None => {
                    let password = get(secrets::Kind::MailboxPassword)
                        .or_else(|| get(secrets::Kind::Password))
                        .ok_or_else(|| {
                            Error::new(
                                ErrorCode::Auth,
                                format!("Sign in to {} again in Settings.", self.email),
                            )
                        })?;
                    let salts: SaltsReply =
                        self.api.json(Method::Get, "/core/v4/keys/salts", None)?;
                    let passphrase =
                        crypto::key_passphrase(salts.key_salts, &user.user.keys, &password)?;
                    let _ = self.secrets.set(
                        &self.account,
                        secrets::Kind::KeyPassphrase,
                        &String::from_utf8_lossy(passphrase.as_bytes()),
                    );
                    passphrase
                }
            };
            let keyring = Keyring::unlock(
                self.pgp.clone(),
                user.user.keys,
                addresses.addresses,
                &passphrase,
            )?;
            self.keyring = Some(keyring);
        }
        self.keyring
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Auth, "The keys are locked."))
    }

    // Mailboxes

    fn refresh_mailboxes(&self, store: &Store) -> Result<HashMap<String, MailboxId>> {
        let folders: LabelsReply = self.api.json(Method::Get, "/core/v4/labels?Type=3", None)?;
        let labels: LabelsReply = self.api.json(Method::Get, "/core/v4/labels?Type=1", None)?;
        let remote = remote_mailboxes(&folders.labels, &labels.labels);
        let mailboxes = store.set_mailboxes(&self.account, &remote)?;
        Ok(mailboxes.into_iter().map(|m| (m.remote, m.id)).collect())
    }

    // Listing

    /// One page of messages, newest first, or those with `ids`.
    fn list(&self, page: usize, ids: Option<&[String]>) -> Result<Vec<ApiMessage>> {
        let mut body = json!({
            "Page": page,
            "PageSize": PAGE,
            "Sort": "Time",
            "Desc": 1,
        });
        if let Some(ids) = ids {
            body["ID"] = json!(ids);
        }
        let reply: MessagesReply = self.api.json_as_get("/mail/v4/messages", body)?;
        Ok(reply.messages)
    }

    /// Saves listings; returns the ids new to the store that arrived.
    fn save_all(
        &self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        messages: &[ApiMessage],
        report: bool,
    ) -> Result<Vec<MessageId>> {
        let mut arrived = Vec::new();
        store.batch(|store| {
            for message in messages {
                if let Some(new) = save(store, &self.account, boxes, message)?
                    && report
                    && is_arrival(message)
                {
                    arrived.push(new);
                }
            }
            Ok(())
        })?;
        Ok(arrived)
    }

    /// Re-reads messages the store has, forgetting those gone.
    fn recheck(
        &self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        ids: &[String],
        report: bool,
    ) -> Result<Vec<MessageId>> {
        let mut arrived = Vec::new();
        for chunk in ids.chunks(PAGE) {
            let found = self.list(0, Some(chunk))?;
            arrived.extend(self.save_all(store, boxes, &found, report)?);
            let present: HashSet<&str> = found.iter().map(|m| m.id.as_str()).collect();
            store.batch(|store| {
                for id in chunk.iter().filter(|id| !present.contains(id.as_str())) {
                    if let Some(gone) = store.by_remote(&self.account, id)? {
                        store.forget(gone)?;
                    }
                }
                Ok(())
            })?;
        }
        Ok(arrived)
    }

    /// The newest messages afresh, and a check on every other stored one,
    /// for a first sync or when the event stream says to start over.
    fn full_sync(
        &mut self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        progress: &mut dyn FnMut(),
    ) -> Result<()> {
        let latest: LatestEvent = self.api.json(Method::Get, "/core/v4/events/latest", None)?;
        let mut listed = HashSet::new();
        let mut page = 0;
        while listed.len() < FIRST_SYNC {
            let messages = self.list(page, None)?;
            let done = messages.len() < PAGE;
            listed.extend(messages.iter().map(|m| m.id.clone()));
            self.save_all(store, boxes, &messages, false)?;
            progress();
            if done {
                break;
            }
            page += 1;
        }
        let mut rest = BTreeSet::new();
        for mailbox in store.mailboxes(Some(&self.account))? {
            for (remote, _) in store.remotes_in(mailbox.id)? {
                if !listed.contains(&remote) {
                    rest.insert(remote);
                }
            }
        }
        let rest: Vec<String> = rest.into_iter().collect();
        self.recheck(store, boxes, &rest, false)?;
        self.fetch_bodies(store, progress)?;
        store.set_sync_state(&self.account, None, &latest.event_id)
    }

    /// Applies the events since `start`; None when they've expired or
    /// Proton says to start over.
    fn event_sync(
        &mut self,
        store: &Store,
        boxes: &mut HashMap<String, MailboxId>,
        start: &str,
        progress: &mut dyn FnMut(),
    ) -> Result<Option<Vec<MessageId>>> {
        let mut id = start.to_string();
        let mut changes: Vec<(String, u8)> = Vec::new();
        let mut labels = false;
        loop {
            let event: Event = match self.api.json(
                Method::Get,
                &format!("/core/v4/events/{}", encode(&id)),
                None,
            ) {
                Ok(event) => event,
                Err(e) if matches!(e.code, ErrorCode::NotFound | ErrorCode::Invalid) => {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            if event.refresh & 1 != 0 {
                return Ok(None);
            }
            changes.extend(event.messages.into_iter().map(|m| (m.id, m.action)));
            labels |= !event.labels.is_empty();
            let more = event.more != 0 && event.event_id != id;
            if !event.event_id.is_empty() {
                id = event.event_id;
            }
            if !more {
                break;
            }
        }
        if labels {
            *boxes = self.refresh_mailboxes(store)?;
        }
        // The last action on each message wins.
        let mut last: HashMap<String, u8> = HashMap::new();
        let mut order = Vec::new();
        for (message, action) in changes {
            if last.insert(message.clone(), action).is_none() {
                order.push(message);
            }
        }
        let (deleted, touched): (Vec<String>, Vec<String>) = order
            .into_iter()
            .partition(|m| last.get(m) == Some(&DELETE));
        store.batch(|store| {
            for id in &deleted {
                if let Some(gone) = store.by_remote(&self.account, id)? {
                    store.forget(gone)?;
                }
            }
            Ok(())
        })?;
        let new = self.recheck(store, boxes, &touched, true)?;
        if !touched.is_empty() || !deleted.is_empty() {
            progress();
        }
        self.fetch_bodies(store, progress)?;
        store.set_sync_state(&self.account, None, &id)?;
        Ok(Some(new))
    }

    /// Downloads the newest bodies the store lacks, a few at a time.
    fn fetch_bodies(&mut self, store: &Store, progress: &mut dyn FnMut()) -> Result<()> {
        let missing = store.incomplete(&self.account, BODIES_UP_FRONT)?;
        for (n, id) in missing.into_iter().enumerate() {
            match self.fetch(store, id) {
                Ok(()) => {}
                Err(e) if e.code == ErrorCode::NotFound => {}
                Err(e) => return Err(e),
            }
            if n % 10 == 9 {
                progress();
            }
        }
        progress();
        Ok(())
    }

    /// A whole message as RFC 822 bytes, or None when it's gone.
    fn download(&mut self, remote: &str) -> Result<Option<Vec<u8>>> {
        let reply: MessageReply = match self.api.json(
            Method::Get,
            &format!("/mail/v4/messages/{}", encode(remote)),
            None,
        ) {
            Ok(reply) => reply,
            Err(e) if e.code == ErrorCode::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let message = reply.message;
        self.unlock()?;
        let keyring = self
            .keyring
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Auth, "The keys are locked."))?;
        let body = keyring.decrypt_body(&message.address_id, &message.body)?;
        let mut attachments = Vec::new();
        // A PGP/MIME body holds its attachments itself.
        if !message.mime_type.eq_ignore_ascii_case("multipart/mixed") {
            for attachment in &message.attachments {
                let data = self.api.call(
                    Method::Get,
                    &format!("/mail/v4/attachments/{}", encode(&attachment.id)),
                    None,
                )?;
                let key_packets = STANDARD
                    .decode(attachment.key_packets.trim())
                    .map_err(|e| {
                        Error::new(
                            ErrorCode::Server,
                            format!("An attachment's keys don't decode: {e}"),
                        )
                    })?;
                let plain = keyring.decrypt_attachment(&message.address_id, &key_packets, &data)?;
                attachments.push((attachment.clone(), plain));
            }
        }
        Ok(Some(message::build(&message, &body, &attachments)))
    }

    // Changes

    fn action(&self, path: &str, body: Value) -> Result<()> {
        let reply: Value = self.api.json(Method::Put, path, Some(body))?;
        // Label changes answer per message.
        if let Some(responses) = reply["Responses"].as_array() {
            for response in responses {
                let code = response["Response"]["Code"].as_i64().unwrap_or(1000);
                if code != 1000 {
                    let body = serde_json::to_vec(&response["Response"]).unwrap_or_default();
                    return Err(api::api_error(422, &body));
                }
            }
        }
        Ok(())
    }

    fn label(&self, id: &str, label: &str, add: bool) -> Result<()> {
        let path = if add {
            "/mail/v4/messages/label"
        } else {
            "/mail/v4/messages/unlabel"
        };
        self.action(path, json!({ "LabelID": label, "IDs": [id] }))
    }

    fn set_flags(&self, id: &str, seen: Option<bool>, flagged: Option<bool>) -> Result<()> {
        match seen {
            Some(true) => self.action("/mail/v4/messages/read", json!({ "IDs": [id] }))?,
            Some(false) => self.action("/mail/v4/messages/unread", json!({ "IDs": [id] }))?,
            None => {}
        }
        if let Some(flagged) = flagged {
            self.label(id, STARRED, flagged)?;
        }
        Ok(())
    }

    /// Moves a message between mailboxes. Proton's locations (Inbox,
    /// Archive, folders…) hold a message one at a time, so labelling it
    /// with one moves it; labels proper come and go beside them.
    fn shift(&self, store: &Store, id: &str, from: MailboxId, to: MailboxId) -> Result<()> {
        let from = store.mailbox(from)?;
        let to = store.mailbox(to)?;
        if to.role == Role::All {
            if from.is_label {
                return self.label(id, &from.remote, false);
            }
            return self.label(id, ARCHIVE, true);
        }
        self.label(id, &to.remote, true)?;
        if from.is_label && from.remote != to.remote {
            self.label(id, &from.remote, false)?;
        } else if to.is_label && from.role != Role::All && !from.is_label {
            // Into a label, out of its place: to the Archive, as Gmail's
            // labels do when a message leaves the Inbox.
            if from.remote != ARCHIVE {
                self.label(id, ARCHIVE, true)?;
            }
        }
        Ok(())
    }

    // Sending

    /// A recipient's public key, if mail to them stays inside Proton.
    fn internal_key(&self, email: &str) -> Result<Option<String>> {
        let path = format!("/core/v4/keys?Email={}", encode(email));
        let reply: KeysReply = match self.api.json(Method::Get, &path, None) {
            Ok(reply) => reply,
            // Proton says there's no such Proton address: it's outside.
            Err(e) if matches!(e.code, ErrorCode::NotFound | ErrorCode::Invalid) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if reply.recipient_type != 1 {
            return Ok(None);
        }
        // Flags: 1 trusted to verify, 2 good for encrypting to.
        Ok(reply
            .keys
            .into_iter()
            .find(|k| k.flags & 2 != 0)
            .map(|k| k.public_key))
    }

    fn upload(&self, draft: &str, part: &Upload<'_>) -> Result<String> {
        let boundary = "monomail-upload-boundary";
        let mut body = Vec::new();
        let mut text = |name: &str, value: &str| {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        };
        text("MessageID", draft);
        text("Filename", &part.name.replace(['"', '\r', '\n'], "_"));
        text("MIMEType", part.mime);
        text("Disposition", part.disposition);
        text("ContentID", part.content_id.unwrap_or(""));
        for (name, data) in [
            ("KeyPackets", &part.key_packets),
            ("DataPacket", &part.data_packet),
            ("Signature", &part.signature),
        ] {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        let bytes = self.api.call(
            Method::Post,
            "/mail/v4/attachments",
            Some((format!("multipart/form-data; boundary={boundary}"), body)),
        )?;
        let reply: AttachmentReply = api::parse(&bytes)?;
        Ok(reply.attachment.id)
    }

    fn delete_draft(&self, id: &str) {
        let _ = self.action("/mail/v4/messages/delete", json!({ "IDs": [id] }));
    }

    /// Makes a draft of `raw` on the server, uploads its attachments and
    /// sends it with a package per recipient.
    fn send_raw(&mut self, raw: &[u8], envelope: &Envelope) -> Result<()> {
        let parsed =
            mime::parse(raw).ok_or_else(|| Error::invalid("The message doesn't parse."))?;
        let (mime_type, body) = match (&parsed.html, &parsed.text) {
            (Some(html), _) => ("text/html", html.clone()),
            (None, Some(text)) => ("text/plain", text.clone()),
            (None, None) => ("text/plain", String::new()),
        };
        // Everyone the envelope names gets it, Bcc'd if no header names them.
        let mut bcc = parsed.bcc.clone();
        let named = |email: &str, list: &[crate::model::Address]| {
            list.iter().any(|a| a.email.eq_ignore_ascii_case(email))
        };
        for email in &envelope.to {
            if !named(email, &parsed.to) && !named(email, &parsed.cc) && !named(email, &bcc) {
                bcc.push(crate::model::Address::new(None, email.trim()));
            }
        }
        let people = |list: &[crate::model::Address]| -> Vec<Value> {
            list.iter()
                .map(|a| json!({ "Name": a.name.clone().unwrap_or_default(), "Address": a.email }))
                .collect()
        };
        let from = if parsed.from.email.is_empty() {
            envelope.from.clone()
        } else {
            parsed.from.email.clone()
        };
        self.unlock()?;
        let keyring = self
            .keyring
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Auth, "The keys are locked."))?;
        let sender = keyring.sender(&from)?;
        let armored = keyring.encrypt_armored(sender, body.as_bytes())?;
        let mut draft = json!({
            "Subject": parsed.subject,
            "Sender": {
                "Name": parsed.from.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| sender.name.clone()),
                "Address": sender.email,
            },
            "ToList": people(&parsed.to),
            "CCList": people(&parsed.cc),
            "BCCList": people(&bcc),
            "Body": armored,
            "MIMEType": mime_type,
            "Unread": 0,
        });
        if let Some(id) = &parsed.message_id {
            draft["ExternalID"] = json!(id);
        }
        let created: MessageReply = self.api.json(
            Method::Post,
            "/mail/v4/messages",
            Some(json!({ "Message": draft })),
        )?;
        let draft_id = created.message.id;
        let sent = self.package_and_send(raw, &parsed, &from, mime_type, &body, &bcc, &draft_id);
        if sent.is_err() {
            self.delete_draft(&draft_id);
        }
        sent
    }

    #[expect(clippy::too_many_arguments, reason = "one send's parts, used once")]
    fn package_and_send(
        &self,
        raw: &[u8],
        parsed: &mime::Parsed,
        from: &str,
        mime_type: &str,
        body: &str,
        bcc: &[crate::model::Address],
        draft: &str,
    ) -> Result<()> {
        let keyring = self
            .keyring
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Auth, "The keys are locked."))?;
        let sender = keyring.sender(from)?;
        // Attachments go up first, each encrypted to the sender's key.
        let mut attachments = Vec::new();
        for attachment in &parsed.attachments {
            let Some(data) = mime::attachment(raw, attachment.index) else {
                continue;
            };
            let split = keyring.encrypt_split(sender, &data, false)?;
            let signature = keyring.sign(sender, &data)?;
            let id = self.upload(
                draft,
                &Upload {
                    name: &attachment.name,
                    mime: &attachment.mime,
                    disposition: if attachment.inline {
                        "inline"
                    } else {
                        "attachment"
                    },
                    content_id: attachment.content_id.as_deref(),
                    key_packets: split.key_packets.clone(),
                    data_packet: split.data_packet.clone(),
                    signature,
                },
            )?;
            attachments.push((id, split));
        }
        let split = keyring.encrypt_split(sender, body.as_bytes(), true)?;
        let mut recipients: Vec<String> = Vec::new();
        for address in parsed.to.iter().chain(&parsed.cc).chain(bcc) {
            let email = address.email.trim().to_string();
            if !email.is_empty() && !recipients.iter().any(|r| r.eq_ignore_ascii_case(&email)) {
                recipients.push(email);
            }
        }
        if recipients.is_empty() {
            return Err(Error::invalid("The message has no recipients."));
        }
        let mut addresses = serde_json::Map::new();
        let mut scheme = 0;
        let mut clear = false;
        for email in recipients {
            match self.internal_key(&email)? {
                Some(key) => {
                    let mut packets = serde_json::Map::new();
                    for (id, attachment) in &attachments {
                        let wrapped = keyring.wrap_session_key(attachment, &key)?;
                        packets.insert(id.clone(), json!(STANDARD.encode(wrapped)));
                    }
                    let body_packet = keyring.wrap_session_key(&split, &key)?;
                    addresses.insert(
                        email,
                        json!({
                            "Type": INTERNAL,
                            "Signature": 1,
                            "BodyKeyPacket": STANDARD.encode(body_packet),
                            "AttachmentKeyPackets": packets,
                        }),
                    );
                    scheme |= INTERNAL;
                }
                None => {
                    addresses.insert(email, json!({ "Type": CLEAR, "Signature": 0 }));
                    scheme |= CLEAR;
                    clear = true;
                }
            }
        }
        let mut package = json!({
            "Addresses": addresses,
            "MIMEType": mime_type,
            "Type": scheme,
            "Body": STANDARD.encode(&split.data_packet),
        });
        if clear {
            // Proton's servers send these in the clear, so they get the keys.
            package["BodyKey"] = json!({
                "Key": STANDARD.encode(&split.session_key),
                "Algorithm": split.algorithm,
            });
            let keys: serde_json::Map<String, Value> = attachments
                .iter()
                .map(|(id, a)| {
                    (
                        id.clone(),
                        json!({ "Key": STANDARD.encode(&a.session_key), "Algorithm": a.algorithm }),
                    )
                })
                .collect();
            package["AttachmentKeys"] = Value::Object(keys);
        }
        let _: Value = self.api.json(
            Method::Post,
            &format!("/mail/v4/messages/{}", encode(draft)),
            Some(json!({ "Packages": [package] })),
        )?;
        Ok(())
    }
}

// Encryption schemes in a send package.
const INTERNAL: u32 = 1;
const CLEAR: u32 = 4;
/// An event's action that deletes.
const DELETE: u8 = 0;

struct Upload<'a> {
    name: &'a str,
    mime: &'a str,
    disposition: &'a str,
    content_id: Option<&'a str>,
    key_packets: Vec<u8>,
    data_packet: Vec<u8>,
    signature: Vec<u8>,
}

impl<P: PGPProviderSync> Backend for Proton<P> {
    fn sync(&mut self, store: &Store, progress: &mut dyn FnMut()) -> Result<Report> {
        let mut boxes = self.refresh_mailboxes(store)?;
        progress();
        let new = match store.sync_state(&self.account, None)? {
            Some(start) => match self.event_sync(store, &mut boxes, &start, progress)? {
                Some(new) => new,
                None => {
                    self.full_sync(store, &boxes, progress)?;
                    Vec::new()
                }
            },
            None => {
                self.full_sync(store, &boxes, progress)?;
                Vec::new()
            }
        };
        Ok(Report { new })
    }

    fn fetch(&mut self, store: &Store, message: MessageId) -> Result<()> {
        let (_, remote) = store.remote(message)?;
        let raw = self
            .download(&remote)?
            .ok_or_else(|| Error::not_found("That message is gone from Proton."))?;
        store.set_raw(message, &raw)
    }

    fn apply(&mut self, store: &Store, op: &Op) -> Result<()> {
        match op {
            Op::Flags { message, set } => {
                let (_, id) = store.remote(*message)?;
                self.set_flags(&id, set.seen, set.flagged)
            }
            Op::Move { message, from, to } => {
                let (_, id) = store.remote(*message)?;
                self.shift(store, &id, *from, *to)
            }
            Op::Label {
                message,
                mailbox,
                add,
            } => {
                let (_, id) = store.remote(*message)?;
                let mailbox = store.mailbox(*mailbox)?;
                match (mailbox.role, mailbox.is_label, add) {
                    (Role::All, _, _) => Ok(()),
                    (_, true, add) => self.label(&id, &mailbox.remote, *add),
                    (_, false, true) => self.label(&id, &mailbox.remote, true),
                    // Out of a location with nowhere named: the Archive.
                    (_, false, false) => self.label(&id, ARCHIVE, true),
                }
            }
            Op::Destroy { message } => {
                let (_, id) = store.remote(*message)?;
                self.action("/mail/v4/messages/delete", json!({ "IDs": [id] }))
            }
            Op::Append {
                raw_from_outbox: None,
                ..
            } => Ok(()),
            Op::Append { .. } => Err(Error::new(
                ErrorCode::Unsupported,
                "Proton's built-in support can't save copies of messages yet.",
            )),
            Op::CreateMailbox { name } => {
                let _: Value = self.api.json(
                    Method::Post,
                    "/core/v4/labels",
                    Some(json!({ "Name": name, "Color": COLOR, "Type": 3 })),
                )?;
                self.refresh_mailboxes(store).map(drop)
            }
            Op::RenameMailbox { mailbox, name } => {
                let mailbox = store.mailbox(*mailbox)?;
                if mailbox.role != Role::Custom {
                    return Err(Error::invalid("Proton's own mailboxes keep their names."));
                }
                let name = name.rsplit('/').next().unwrap_or(name);
                let _: Value = self.api.json(
                    Method::Put,
                    &format!("/core/v4/labels/{}", encode(&mailbox.remote)),
                    Some(json!({
                        "Name": name,
                        "Color": mailbox.color.unwrap_or_else(|| COLOR.into()),
                    })),
                )?;
                self.refresh_mailboxes(store).map(drop)
            }
            Op::DeleteMailbox { mailbox } => {
                let mailbox = store.mailbox(*mailbox)?;
                if mailbox.role != Role::Custom {
                    return Err(Error::invalid("Proton's own mailboxes can't be deleted."));
                }
                match self.api.call(
                    Method::Delete,
                    &format!("/core/v4/labels/{}", encode(&mailbox.remote)),
                    None,
                ) {
                    Err(e) if e.code != ErrorCode::NotFound => return Err(e),
                    _ => {}
                }
                self.refresh_mailboxes(store).map(drop)
            }
        }
    }

    fn send(&mut self, _store: &Store, raw: &[u8], envelope: &Envelope) -> Result<Filed> {
        self.send_raw(raw, envelope)?;
        Ok(Filed::ByServer)
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool> {
        let since = match &self.watched {
            Some(id) => id.clone(),
            None => {
                let latest: LatestEvent =
                    self.api.json(Method::Get, "/core/v4/events/latest", None)?;
                self.watched = Some(latest.event_id.clone());
                latest.event_id
            }
        };
        // Proton has no push for third-party clients: look every minute.
        let (_keep, quiet) = mpsc::channel::<()>();
        let _ = quiet.recv_timeout(timeout.min(POLL));
        let event: Event = self.api.json(
            Method::Get,
            &format!("/core/v4/events/{}", encode(&since)),
            None,
        )?;
        let changed = event.refresh != 0
            || event.more != 0
            || !event.messages.is_empty()
            || !event.labels.is_empty();
        if !event.event_id.is_empty() {
            self.watched = Some(event.event_id);
        }
        Ok(changed)
    }

    fn labels(&self) -> bool {
        true
    }
}

// Proton's JSON

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserReply {
    user: User,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct User {
    #[serde(default)]
    keys: Vec<LockedKey>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AddressesReply {
    #[serde(default)]
    addresses: Vec<ApiAddress>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct SaltsReply {
    #[serde(default)]
    key_salts: Vec<Salt>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LabelsReply {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Label {
    #[serde(rename = "ID")]
    id: String,
    name: String,
    path: Option<String>,
    color: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MessagesReply {
    #[serde(default)]
    messages: Vec<ApiMessage>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct MessageReply {
    message: ApiMessage,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct AttachmentReply {
    attachment: AttachmentId,
}

#[derive(Debug, Deserialize)]
struct AttachmentId {
    #[serde(rename = "ID")]
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LatestEvent {
    #[serde(rename = "EventID")]
    event_id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Event {
    #[serde(rename = "EventID")]
    event_id: String,
    more: u8,
    refresh: u32,
    messages: Vec<MessageEvent>,
    labels: Vec<Value>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct MessageEvent {
    #[serde(rename = "ID")]
    id: String,
    action: u8,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct KeysReply {
    keys: Vec<PublicKey>,
    recipient_type: u8,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct PublicKey {
    flags: u32,
    public_key: String,
}

// Pure helpers

fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// The mailboxes: Proton's system ones, then folders, then labels.
fn remote_mailboxes(folders: &[Label], labels: &[Label]) -> Vec<RemoteMailbox> {
    let system = [
        (INBOX, Role::Inbox),
        (DRAFTS, Role::Drafts),
        (SENT, Role::Sent),
        (ARCHIVE, Role::Archive),
        (SPAM, Role::Junk),
        (TRASH, Role::Trash),
        (ALL_MAIL, Role::All),
    ];
    let mut out: Vec<RemoteMailbox> = system
        .into_iter()
        .map(|(id, role)| RemoteMailbox {
            remote: id.into(),
            name: role.name().into(),
            path: role.name().into(),
            role,
            is_label: false,
            color: None,
        })
        .collect();
    for (list, is_label) in [(folders, false), (labels, true)] {
        for label in list {
            let path = label
                .path
                .clone()
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| label.name.clone())
                .trim_matches('/')
                .to_string();
            out.push(RemoteMailbox {
                remote: label.id.clone(),
                name: path.rsplit('/').next().unwrap_or(&path).to_string(),
                path,
                role: Role::Custom,
                is_label,
                color: label.color.clone().filter(|c| !c.is_empty()),
            });
        }
    }
    out
}

/// A message's flags and mailboxes from its labels.
fn placement(message: &ApiMessage, boxes: &HashMap<String, MailboxId>) -> (Flags, Vec<MailboxId>) {
    let has = |label: &str| message.label_ids.iter().any(|l| l == label);
    let flags = Flags {
        seen: !message.unread,
        flagged: has(STARRED),
        answered: message.is_replied || message.is_replied_all,
        forwarded: message.is_forwarded,
        draft: has(DRAFTS) || has(ALL_DRAFTS),
    };
    let mut mailboxes: Vec<MailboxId> = Vec::new();
    // All Mail holds everything outside Spam and Trash, as Monomail's does.
    let all = (!has(SPAM) && !has(TRASH)).then_some(ALL_MAIL);
    for label in message
        .label_ids
        .iter()
        .map(String::as_str)
        .filter(|l| *l != ALL_MAIL)
        .chain(all)
    {
        if let Some(&id) = boxes.get(label)
            && !mailboxes.contains(&id)
        {
            mailboxes.push(id);
        }
    }
    (flags, mailboxes)
}

/// Whether a message came in, rather than being written or sent here.
fn is_arrival(message: &ApiMessage) -> bool {
    !message
        .label_ids
        .iter()
        .any(|l| matches!(l.as_str(), ALL_DRAFTS | ALL_SENT | SENT | DRAFTS))
}

/// Saves a listing: headers for a message new to the store, else its flags
/// and mailboxes. Returns its id when it's new.
fn save(
    store: &Store,
    account: &AccountId,
    boxes: &HashMap<String, MailboxId>,
    message: &ApiMessage,
) -> Result<Option<MessageId>> {
    let (flags, mailboxes) = placement(message, boxes);
    let existing = store.by_remote(account, &message.id)?;
    if mailboxes.is_empty() {
        if let Some(id) = existing {
            store.forget(id)?;
        }
        return Ok(None);
    }
    let incoming = Incoming {
        remote: message.id.clone(),
        raw: message::header_block(message),
        complete: false,
        flags,
        mailboxes: mailboxes.iter().map(|m| (*m, None)).collect(),
        thread: (!message.conversation_id.is_empty()).then(|| message.conversation_id.clone()),
        received: Some(message.time),
        size: message.size as usize,
        preview: None,
    };
    let id = store.upsert(account, &incoming)?;
    if existing.is_some() {
        for (mailbox, _) in store.memberships(id)? {
            if !mailboxes.contains(&mailbox) {
                store.remove_from(id, mailbox)?;
            }
        }
        return Ok(None);
    }
    Ok(Some(id))
}

#[cfg(test)]
mod tests;
