//! Everything a person or an agent can do with their mail, in one place:
//! the window and the MCP tools both call [`Mail`], so they never differ.

use crate::accounts::{Account, Accounts, Auth, Protocol};
use crate::actions::{self, Action, Undo};
use crate::backend;
use crate::calendar::Answer;
use crate::compose::{self, AttachmentDraft, Draft, Source};
use crate::html::{self, Clean, Remote};
use crate::model::{
    AccountId, Address, Attachment, Mailbox, Message, MessageId, Summary, ThreadId,
};
use crate::rules::{Rule, Rules};
use crate::secrets::{self, Secrets};
use crate::store::{Contact, List, Op, OutState, Outgoing, Store};
use crate::sync::{Engine, Listener, Options};
use crate::unsubscribe::{self, How};
use crate::{Error, ErrorCode, Result, mime, pgp};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Settings that aren't about one account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// How long Undo Send has, in seconds; zero sends at once.
    pub undo_send: u32,
    /// Load remote images for everyone, not only trusted senders.
    pub load_remote: bool,
    /// One row per conversation.
    pub threaded: bool,
    /// Notify of new mail in the inbox.
    pub notify: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            undo_send: 10,
            load_remote: false,
            threaded: true,
            notify: true,
        }
    }
}

/// When a message goes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(tag = "when", rename_all = "snake_case")]
pub enum When {
    /// After the Undo Send delay.
    Now,
    /// At this time, in seconds since 1970.
    At { at: i64 },
}

/// A message as the reader shows it.
#[derive(Clone, Debug)]
pub struct Reading {
    pub message: Message,
    /// The sanitized HTML, with inline images as data URLs.
    pub html: Option<Clean>,
    /// Whether remote content is shown for this sender.
    pub remote: bool,
}

pub struct Mail {
    store: Mutex<Store>,
    db: PathBuf,
    dir: PathBuf,
    accounts: Accounts,
    secrets: Secrets,
    rules: Rules,
    engine: Option<Arc<Engine>>,
    settings: Mutex<Settings>,
    /// Passphrases of PGP keys, by fingerprint, kept until the app quits.
    passphrases: Mutex<HashMap<String, String>>,
}

impl Mail {
    /// Opens the store in `dir` and starts syncing, telling `listener` what
    /// changes.
    pub fn open(dir: &Path, options: Options, listener: Listener) -> Result<Mail> {
        std::fs::create_dir_all(dir)?;
        let db = dir.join("mail.sqlite");
        let store = Store::open(&db)?;
        let accounts = Accounts::at(dir.join("accounts.json"));
        let secrets = Secrets::System;
        let rules = Rules::at(dir.join("rules.json"));
        let settings = std::fs::read(dir.join("settings.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let engine = Engine::start(
            db.clone(),
            accounts.clone(),
            secrets.clone(),
            rules.clone(),
            options,
            listener,
        );
        Ok(Mail {
            store: Mutex::new(store),
            db,
            dir: dir.to_path_buf(),
            accounts,
            secrets,
            rules,
            engine: Some(engine),
            settings: Mutex::new(settings),
            passphrases: Mutex::default(),
        })
    }

    /// A Mail over a store that never syncs, for tests and snapshots.
    pub fn offline(dir: &Path, store: Store) -> Mail {
        Mail {
            store: Mutex::new(store),
            db: dir.join("mail.sqlite"),
            dir: dir.to_path_buf(),
            accounts: Accounts::at(dir.join("accounts.json")),
            secrets: Secrets::File(dir.join("secrets.json")),
            rules: Rules::at(dir.join("rules.json")),
            engine: None,
            settings: Mutex::new(Settings::default()),
            passphrases: Mutex::default(),
        }
    }

    /// The store, for reads the facade doesn't cover.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn database(&self) -> &Path {
        &self.db
    }

    fn flush(&self, account: Option<&AccountId>) {
        if let Some(engine) = &self.engine {
            engine.flush(account);
        }
    }

    pub fn sync_now(&self, account: Option<&AccountId>) {
        if let Some(engine) = &self.engine {
            engine.sync(account);
        }
    }

    // Settings

    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_settings(&self, settings: Settings) -> Result<()> {
        let bytes =
            serde_json::to_vec_pretty(&settings).map_err(|e| Error::invalid(e.to_string()))?;
        crate::write_atomically(&self.dir.join("settings.json"), &bytes)?;
        *self.settings.lock().unwrap_or_else(PoisonError::into_inner) = settings;
        Ok(())
    }

    // Accounts

    pub fn accounts(&self) -> Vec<Account> {
        self.accounts.list()
    }

    pub fn account(&self, id: &AccountId) -> Result<Account> {
        self.accounts
            .get(id)
            .ok_or_else(|| Error::not_found(format!("There's no account {id}.")))
    }

    /// Keeps a separate password for sending, for an outgoing server that
    /// has its own, as Proton Mail Bridge's can. Sending uses it from the
    /// next connection on.
    pub fn set_smtp_password(&self, id: &AccountId, password: &str) -> Result<()> {
        self.secrets
            .set(id, secrets::Kind::SmtpPassword, password)
            .map_err(|e| {
                Error::new(ErrorCode::Store, format!("Couldn't save the password: {e}"))
            })?;
        if let Some(engine) = &self.engine {
            engine.refresh();
        }
        Ok(())
    }

    /// Checks the credentials by connecting, then saves the account. A
    /// password or refresh token goes to the keychain, never to disk in
    /// the clear.
    pub fn add_account(&self, mut account: Account, secret: &str) -> Result<Account> {
        if let Protocol::ProtonApi { .. } = account.protocol {
            let form = backend::proton::SignIn {
                password: secret.to_string(),
                ..Default::default()
            };
            return self.add_proton_account(account, &form);
        }
        if account.id.0.is_empty() {
            account.id = self.accounts.new_id(&account.email);
        }
        let kind = match account.auth {
            Auth::Password => secrets::Kind::Password,
            Auth::OAuth(_) => secrets::Kind::RefreshToken,
        };
        self.secrets.set(&account.id, kind, secret).map_err(|e| {
            Error::new(ErrorCode::Store, format!("Couldn't save the password: {e}"))
        })?;
        if let Err(e) = backend::connect(&account, &self.secrets) {
            self.secrets.forget(&account.id);
            return Err(e);
        }
        self.accounts.save(account.clone())?;
        if let Some(engine) = &self.engine {
            engine.refresh();
        }
        Ok(account)
    }

    /// Signs in to Proton's API directly, without Bridge (experimental),
    /// checks the mail keys unlock, then saves the account. `form` carries a
    /// mailbox password for two-password mode, a two-factor code, and the
    /// link of a human check done in the browser, as Proton asks for them;
    /// each failure says which it needs.
    pub fn add_proton_account(
        &self,
        mut account: Account,
        form: &backend::proton::SignIn,
    ) -> Result<Account> {
        if !matches!(account.protocol, Protocol::ProtonApi { .. }) {
            return Err(Error::invalid("That account doesn't use Proton's API."));
        }
        if account.id.0.is_empty() {
            account.id = self.accounts.new_id(&account.email);
        }
        backend::proton::sign_in(&account, &self.secrets, form)?;
        if let Err(e) = self.accounts.save(account.clone()) {
            self.secrets.forget(&account.id);
            return Err(e.into());
        }
        if let Some(engine) = &self.engine {
            engine.refresh();
        }
        Ok(account)
    }

    /// Saves changes to an account's name, signature, aliases or color.
    pub fn update_account(&self, account: Account) -> Result<()> {
        self.account(&account.id)?;
        self.accounts.save(account)?;
        Ok(())
    }

    /// Signs out and deletes the account's mail from this computer; the
    /// server keeps it.
    pub fn remove_account(&self, id: &AccountId) -> Result<()> {
        self.account(id)?;
        self.accounts.remove(id)?;
        self.secrets.forget(id);
        if let Some(engine) = &self.engine {
            engine.refresh();
        }
        self.store().forget_account(id)
    }

    pub fn reorder_accounts(&self, order: &[AccountId]) -> Result<()> {
        Ok(self.accounts.reorder(order)?)
    }

    // Reading

    pub fn mailboxes(&self, account: Option<&AccountId>) -> Result<Vec<Mailbox>> {
        self.store().mailboxes(account)
    }

    pub fn list(&self, list: &List) -> Result<Vec<Summary>> {
        self.store().list(list)
    }

    /// A conversation's messages, oldest first.
    pub fn thread(&self, thread: ThreadId) -> Result<Vec<Summary>> {
        self.store().thread(thread)
    }

    pub fn thread_of(&self, message: MessageId) -> Result<ThreadId> {
        self.store().thread_of(message)
    }

    pub fn summary(&self, message: MessageId) -> Result<Summary> {
        self.store().summary_of(message)
    }

    /// A whole message, asking the server for its body if it isn't here.
    pub fn message(&self, id: MessageId) -> Result<Message> {
        let stored = self.store().message(id)?;
        if let Some(message) = stored {
            return Ok(self.opened(id, message));
        }
        let (account, _) = self.store().remote(id)?;
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::Network, "This message hasn't downloaded."))?;
        engine.fetch(&account, id)?;
        let message = self
            .store()
            .message(id)?
            .ok_or_else(|| Error::new(ErrorCode::Server, "The server didn't send the message."))?;
        Ok(self.opened(id, message))
    }

    // OpenPGP

    pub fn keyring(&self) -> Result<pgp::Keyring> {
        pgp::Keyring::at(self.dir.join("pgp"))
    }

    /// Remembers a key's passphrase until the app quits.
    pub fn unlock_key(&self, fingerprint: &str, passphrase: &str) {
        self.passphrases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(fingerprint.to_string(), passphrase.to_string());
    }

    fn passphrase(&self, key: &pgp::KeyInfo) -> Option<String> {
        self.passphrases
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key.fingerprint)
            .cloned()
    }

    /// A message's raw bytes, decrypted if it was encrypted.
    fn opened_raw(&self, id: MessageId) -> Result<Vec<u8>> {
        let (raw, _) = self.store().raw(id)?;
        if !pgp_inside(&raw) {
            return Ok(raw);
        }
        let ring = self.keyring()?;
        Ok(pgp::open(&raw, &ring, &|key| self.passphrase(key)).map_or(raw, |(inner, _)| inner))
    }

    /// Decrypts and checks the signature of a message that has PGP in it.
    fn opened(&self, id: MessageId, message: Message) -> Message {
        let Ok((raw, _)) = self.store().raw(id) else {
            return message;
        };
        // A sender's Autocrypt header offers their key for replies.
        if has_header(&raw, b"autocrypt:")
            && let Ok(ring) = self.keyring()
        {
            let _ = ring.learn_autocrypt(&raw);
        }
        if !pgp_inside(&raw) {
            return message;
        }
        let Ok(ring) = self.keyring() else {
            return message;
        };
        match pgp::open(&raw, &ring, &|key| self.passphrase(key)) {
            Ok((inner, security)) => {
                let mut opened = Store::message_from(message.summary.clone(), &inner);
                opened.security.encrypted |= security.encrypted;
                opened.security.signed |= security.signed;
                if security.verified.is_some() {
                    opened.security.verified = security.verified;
                }
                opened
            }
            Err(e) => {
                let mut message = message;
                message.security.encrypted = true;
                if message.text.is_none() && message.html.is_none() {
                    message.text = Some(format!("This message is encrypted. {}", e.message));
                }
                message
            }
        }
    }

    /// A message ready for the reader: remote content held back unless the
    /// sender is trusted or `remote` asks for it, inline images inlined.
    pub fn read(&self, id: MessageId, remote: bool) -> Result<Reading> {
        let message = self.message(id)?;
        let trusted =
            self.settings().load_remote || self.store().trusts(&message.summary.from.email)?;
        let remote = remote || trusted;
        let html = match &message.html {
            Some(body) => {
                let raw = self.opened_raw(id)?;
                let mut cids = HashMap::new();
                for attachment in &message.attachments {
                    if let Some(cid) = &attachment.content_id
                        && let Some((mime, bytes)) = mime::inline_by_cid(&raw, cid)
                    {
                        cids.insert(
                            cid.clone(),
                            format!("data:{mime};base64,{}", STANDARD.encode(bytes)),
                        );
                    }
                }
                Some(html::sanitize(
                    body,
                    if remote { Remote::Allow } else { Remote::Block },
                    &cids,
                ))
            }
            None => None,
        };
        Ok(Reading {
            message,
            html,
            remote,
        })
    }

    pub fn attachment(&self, message: MessageId, index: usize) -> Result<(Attachment, Vec<u8>)> {
        let found = self.message(message)?;
        let attachment = found
            .attachments
            .into_iter()
            .find(|a| a.index == index)
            .ok_or_else(|| Error::not_found("The message has no such attachment."))?;
        let raw = self.opened_raw(message)?;
        let bytes = mime::attachment(&raw, index)
            .ok_or_else(|| Error::not_found("The attachment is empty."))?;
        Ok((attachment, bytes))
    }

    /// Saves an attachment into `dir`, never over another file.
    pub fn save_attachment(&self, message: MessageId, index: usize, dir: &Path) -> Result<PathBuf> {
        let (attachment, bytes) = self.attachment(message, index)?;
        let name = safe_name(&attachment.name);
        let mut path = dir.join(&name);
        let (stem, ext) = match name.rsplit_once('.') {
            Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
            _ => (name.clone(), String::new()),
        };
        let mut n = 2;
        while path.exists() {
            path = dir.join(format!("{stem} {n}{ext}"));
            n += 1;
        }
        std::fs::write(&path, bytes)?;
        Ok(path)
    }

    pub fn trust_sender(&self, email: &str, trusted: bool) -> Result<()> {
        self.store().trust_sender(email, trusted)
    }

    pub fn contacts(&self, prefix: &str, limit: usize) -> Result<Vec<Contact>> {
        self.store().contacts(prefix, limit)
    }

    pub fn unread(&self) -> Result<u32> {
        self.store().unread_inbox()
    }

    // Changing mail

    /// Does `action` to the messages (and, for most actions, their whole
    /// conversations) here at once, and on the server soon after.
    pub fn act(&self, messages: &[MessageId], action: &Action) -> Result<Undo> {
        let undo = actions::apply_all(&self.store(), &self.accounts.list(), messages, action)?;
        self.flush(None);
        Ok(undo)
    }

    pub fn undo(&self, undo: &Undo) -> Result<()> {
        actions::undo(&self.store(), &self.accounts.list(), undo)?;
        self.flush(None);
        Ok(())
    }

    pub fn create_mailbox(&self, account: &AccountId, name: &str) -> Result<()> {
        let name = name.trim();
        if name.is_empty() {
            return Err(Error::invalid("A mailbox needs a name."));
        }
        self.account(account)?;
        self.store()
            .enqueue(account, &Op::CreateMailbox { name: name.into() })?;
        self.flush(Some(account));
        self.sync_now(Some(account));
        Ok(())
    }

    pub fn rename_mailbox(&self, mailbox: crate::model::MailboxId, name: &str) -> Result<()> {
        let found = self.store().mailbox(mailbox)?;
        if found.role != crate::model::Role::Custom {
            return Err(Error::invalid(format!("{} can't be renamed.", found.name)));
        }
        self.store().enqueue(
            &found.account,
            &Op::RenameMailbox {
                mailbox,
                name: name.trim().into(),
            },
        )?;
        self.flush(Some(&found.account));
        self.sync_now(Some(&found.account));
        Ok(())
    }

    /// Deletes a mailbox and, on most servers, the mail only it holds.
    pub fn delete_mailbox(&self, mailbox: crate::model::MailboxId) -> Result<()> {
        let found = self.store().mailbox(mailbox)?;
        if found.role != crate::model::Role::Custom {
            return Err(Error::invalid(format!("{} can't be deleted.", found.name)));
        }
        self.store()
            .enqueue(&found.account, &Op::DeleteMailbox { mailbox })?;
        self.flush(Some(&found.account));
        self.sync_now(Some(&found.account));
        Ok(())
    }

    // Writing

    pub fn new_draft(&self, account: Option<&AccountId>) -> Result<Draft> {
        let account = match account {
            Some(id) => self.account(id)?,
            None => self
                .accounts
                .list()
                .into_iter()
                .next()
                .ok_or_else(|| Error::invalid("Add an account first."))?,
        };
        Ok(Draft::new(&account))
    }

    pub fn reply(&self, message: MessageId, all: bool) -> Result<Draft> {
        let found = self.message(message)?;
        let account = self.account(&found.summary.account)?;
        Ok(compose::reply(&account, &found, all))
    }

    pub fn forward(&self, message: MessageId) -> Result<Draft> {
        let found = self.message(message)?;
        let account = self.account(&found.summary.account)?;
        Ok(compose::forward(&account, &found))
    }

    /// Opens a saved draft.
    pub fn draft(&self, id: i64) -> Result<Draft> {
        let (_, body) = self.store().draft(id)?;
        let mut draft: Draft = serde_json::from_str(&body)
            .map_err(|e| Error::invalid(format!("The draft is damaged: {e}")))?;
        draft.id = Some(id);
        Ok(draft)
    }

    pub fn drafts(&self) -> Result<Vec<Draft>> {
        let rows = self.store().drafts()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, _, body, _)| {
                let mut draft: Draft = serde_json::from_str(&body).ok()?;
                draft.id = Some(id);
                Some(draft)
            })
            .collect())
    }

    /// Keeps a draft on this computer; returns its id.
    pub fn save_draft(&self, draft: &Draft) -> Result<i64> {
        let body = serde_json::to_string(draft).map_err(|e| Error::invalid(e.to_string()))?;
        self.store().save_draft(draft.id, &draft.account, &body)
    }

    pub fn discard_draft(&self, id: i64) -> Result<()> {
        self.store().discard_draft(id)
    }

    pub fn attach(&self, draft: &mut Draft, path: PathBuf) -> Result<()> {
        draft.attachments.push(compose::attach_file(path)?);
        Ok(())
    }

    fn attachment_bytes(&self, attachment: &AttachmentDraft) -> Result<Vec<u8>> {
        match &attachment.source {
            Source::File { path } => std::fs::read(path)
                .map_err(|e| Error::invalid(format!("Can't read {}: {e}", path.display()))),
            Source::Message { message, index } => Ok(self.attachment(*message, *index)?.1),
        }
    }

    /// Queues a draft to go out: after the Undo Send delay, or at a time.
    /// Returns the outbox id, for [`Mail::cancel_send`].
    pub fn send(&self, draft: &Draft, when: When) -> Result<i64> {
        if let Some(problem) = draft.problem() {
            return Err(Error::invalid(problem));
        }
        self.account(&draft.account)?;
        let mut attachments = Vec::new();
        for attachment in &draft.attachments {
            attachments.push((attachment.clone(), self.attachment_bytes(attachment)?));
        }
        let now = crate::now();
        let mut built = compose::build(draft, attachments, now)?;
        if draft.sign || draft.encrypt {
            built.raw = self.keyring()?.protect(
                &built.raw,
                &built.envelope.from,
                &built.envelope.to,
                draft.sign,
                draft.encrypt,
                &|key| self.passphrase(key),
            )?;
        }
        let draft_id = self.save_draft(draft)?;
        let send_at = match when {
            When::Now => now + i64::from(self.settings().undo_send),
            When::At { at } => at.max(now),
        };
        let id = self.store().queue_send(&Outgoing {
            id: 0,
            account: draft.account.clone(),
            raw: built.raw,
            envelope: built.envelope,
            subject: draft.subject.clone(),
            send_at,
            state: OutState::Waiting,
            error: None,
            reply_to_message: draft.original,
            draft: Some(draft_id),
        })?;
        self.flush(Some(&draft.account));
        Ok(id)
    }

    /// Takes a message back out of the outbox and reopens its draft, if
    /// it hasn't gone yet.
    pub fn cancel_send(&self, outbox: i64) -> Result<Draft> {
        let out = self.store().outgoing(outbox)?;
        if !self.store().unsend(outbox)? {
            return Err(Error::invalid("It's already sending."));
        }
        match out.draft {
            Some(draft) => self.draft(draft),
            None => Err(Error::not_found("Its draft wasn't kept.")),
        }
    }

    /// Tries a failed message again now.
    pub fn retry_send(&self, outbox: i64) -> Result<()> {
        let out = self.store().outgoing(outbox)?;
        self.store().reschedule(outbox, crate::now())?;
        self.flush(Some(&out.account));
        Ok(())
    }

    pub fn outbox(&self) -> Result<Vec<Outgoing>> {
        self.store().outbox()
    }

    /// Answers a calendar invitation.
    pub fn rsvp(&self, message: MessageId, answer: Answer) -> Result<()> {
        let found = self.message(message)?;
        let invite = found
            .invite
            .clone()
            .ok_or_else(|| Error::invalid("The message isn't an invitation."))?;
        let account = self.account(&found.summary.account)?;
        let now = crate::now();
        let built = compose::invite_reply(&account, &found, &invite, answer, now)?;
        self.store().queue_send(&Outgoing {
            id: 0,
            account: account.id.clone(),
            raw: built.raw,
            envelope: built.envelope,
            subject: format!("{}: {}", answer.verb(), invite.summary),
            send_at: now,
            state: OutState::Waiting,
            error: None,
            reply_to_message: Some(message),
            draft: None,
        })?;
        self.flush(Some(&account.id));
        Ok(())
    }

    /// Leaves the mailing list a message came from: by one-click where the
    /// list allows, else by mail; a web page is returned for the user.
    pub fn unsubscribe(&self, message: MessageId) -> Result<How> {
        let found = self.message(message)?;
        let with = found
            .unsubscribe
            .clone()
            .ok_or_else(|| Error::invalid("The message doesn't say how to unsubscribe."))?;
        let how = unsubscribe::unsubscribe(&with)?;
        if let How::Mail { to, subject } = &how {
            let account = self.account(&found.summary.account)?;
            let mut draft = Draft::new(&account);
            draft.to = vec![to.clone()];
            draft.subject = subject.clone();
            draft.body = "unsubscribe".into();
            self.send(&draft, When::At { at: crate::now() })?;
        }
        Ok(how)
    }

    // Rules

    pub fn rules(&self) -> Vec<Rule> {
        self.rules.list()
    }

    pub fn save_rules(&self, rules: &[Rule]) -> Result<()> {
        Ok(self.rules.save(rules)?)
    }

    /// Who an address is, for the composer: the account's identities first.
    pub fn identities(&self, account: &AccountId) -> Result<Vec<Address>> {
        Ok(self.account(account)?.identities())
    }

    /// Whether an account's server keeps labels (Gmail, JMAP) or folders.
    pub fn uses_labels(&self, account: &AccountId) -> Result<bool> {
        Ok(actions::uses_labels(&self.account(account)?))
    }

    pub fn protocol_name(account: &Account) -> &'static str {
        match account.protocol {
            Protocol::Imap { .. } => "IMAP",
            Protocol::Jmap { .. } => "JMAP",
            Protocol::Gmail => "Gmail",
            Protocol::ProtonApi { .. } => "Proton (experimental)",
        }
    }
}

/// Whether a message's header names `field`, lowercase with its colon.
fn has_header(raw: &[u8], field: &[u8]) -> bool {
    let end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .unwrap_or(raw.len().min(64 * 1024));
    raw[..end]
        .split(|b| *b == b'\n')
        .any(|line| line.len() >= field.len() && line[..field.len()].eq_ignore_ascii_case(field))
}

/// Whether a message carries OpenPGP: encrypted, signed or inline.
fn pgp_inside(raw: &[u8]) -> bool {
    let head = &raw[..raw.len().min(64 * 1024)];
    let has = |needle: &[u8]| {
        head.windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    };
    has(b"multipart/encrypted") || has(b"application/pgp-signature") || has(b"-----BEGIN PGP")
}

/// A file name with no path in it.
fn safe_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '\0') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "attachment".into()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Security, Server};
    use crate::model::Role;
    use crate::search::Query;
    use crate::store::View;
    use crate::store::tests::{boxes, incoming, raw};

    fn mail() -> (tempfile::TempDir, Mail, AccountId) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::memory().unwrap();
        let account = AccountId("me".into());
        let mut mailboxes = boxes();
        mailboxes.push(crate::store::RemoteMailbox {
            remote: "Archive".into(),
            name: "Archive".into(),
            path: "Archive".into(),
            role: Role::Archive,
            is_label: false,
            color: None,
        });
        store.set_mailboxes(&account, &mailboxes).unwrap();
        let mail = Mail::offline(dir.path(), store);
        mail.accounts
            .save(Account {
                id: account.clone(),
                label: "Me".into(),
                name: "Me".into(),
                email: "me@example.com".into(),
                aliases: vec![],
                protocol: Protocol::Imap {
                    imap: Server::new("imap.example.com", 993, Security::Tls),
                    smtp: Server::new("smtp.example.com", 587, Security::StartTls),
                    login: None,
                },
                auth: Auth::Password,
                color: None,
                signature: None,
                keep_days: None,
            })
            .unwrap();
        (dir, mail, account)
    }

    fn inbox(mail: &Mail, account: &AccountId) -> crate::model::MailboxId {
        mail.store()
            .mailbox_with_role(account, Role::Inbox)
            .unwrap()
            .unwrap()
            .id
    }

    #[test]
    fn sends_after_the_undo_delay_and_can_be_taken_back() {
        let (_dir, mail, account) = mail();
        let mut draft = mail.new_draft(Some(&account)).unwrap();
        draft.to = vec![Address::new(None, "you@example.com")];
        draft.subject = "Hi".into();
        draft.body = "Hello".into();
        let out = mail.send(&draft, When::Now).unwrap();
        let queued = mail.outbox().unwrap();
        assert_eq!(queued.len(), 1);
        assert!(queued[0].send_at >= crate::now() + 9);
        let back = mail.cancel_send(out).unwrap();
        assert_eq!(back.subject, "Hi");
        assert!(mail.outbox().unwrap().is_empty());
        assert_eq!(mail.drafts().unwrap().len(), 1);
    }

    #[test]
    fn refuses_a_message_with_no_one_to_send_to() {
        let (_dir, mail, account) = mail();
        let draft = mail.new_draft(Some(&account)).unwrap();
        assert_eq!(
            mail.send(&draft, When::Now).unwrap_err().code,
            ErrorCode::Invalid
        );
    }

    #[test]
    fn reads_with_remote_images_held_back_until_trusted() {
        let (_dir, mail, account) = mail();
        let html = "From: News <news@example.com>\r\nTo: me@example.com\r\nSubject: News\r\nMessage-ID: <n@x>\r\nDate: Mon, 1 Dec 2025 10:00:00 +0000\r\nContent-Type: text/html\r\n\r\n<p>Hi<img src=\"https://example.com/a.png\"></p>";
        let inbox = inbox(&mail, &account);
        let id = mail
            .store()
            .upsert(&account, &incoming("1", html.as_bytes().to_vec(), inbox))
            .unwrap();
        let reading = mail.read(id, false).unwrap();
        assert_eq!(reading.html.as_ref().unwrap().blocked, 1);
        mail.trust_sender("news@example.com", true).unwrap();
        let reading = mail.read(id, false).unwrap();
        assert!(reading.remote);
        assert_eq!(reading.html.unwrap().blocked, 0);
    }

    #[test]
    fn archives_and_undoes() {
        let (_dir, mail, account) = mail();
        let inbox = inbox(&mail, &account);
        let id = mail
            .store()
            .upsert(
                &account,
                &incoming(
                    "1",
                    raw(
                        "<a@x>",
                        "Hello",
                        "a@example.com",
                        "Mon, 1 Dec 2025 10:00:00 +0000",
                        None,
                        "Hi",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        let list = List {
            view: Some(View::Role { role: Role::Inbox }),
            query: Query::default(),
            threaded: true,
            limit: 50,
            offset: 0,
            after: None,
        };
        let undo = mail.act(&[id], &Action::Archive).unwrap();
        assert!(mail.list(&list).unwrap().is_empty());
        mail.undo(&undo).unwrap();
        assert_eq!(mail.list(&list).unwrap().len(), 1);
    }

    #[test]
    fn saves_attachments_without_overwriting() {
        assert_eq!(safe_name("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe_name(""), "attachment");
    }
}
