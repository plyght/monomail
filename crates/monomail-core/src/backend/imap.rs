//! IMAP4rev1 with the extensions servers offer: MOVE, UIDPLUS, IDLE and
//! SPECIAL-USE. Sending goes over SMTP (`smtp.rs`).
//!
//! IMAP keeps a copy of a message per folder, each with a UID that holds while
//! the folder's UIDVALIDITY does. A message's server id here is its folder,
//! that UIDVALIDITY and its UID, so a move gives it a new one.

use super::{Backend, Credential, Filed, Report, network, server, smtp};
use crate::accounts::{Account, Protocol, Security, Server};
use crate::model::{Flags, MailboxId, MessageId, Role};
use crate::store::{Envelope, FlagChange, Incoming, Op, RemoteMailbox, Store};
use crate::{Error, ErrorCode, Result};
use imap::extensions::idle::WaitOutcome;
use imap::types::Flag;
use imap::{ClientBuilder, ConnectionMode};
use imap_proto::NameAttribute;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

type Session = imap::Session<imap::Connection>;

pub struct Imap {
    session: Session,
    account: Account,
    smtp: Server,
    user: String,
    credential: Credential,
    /// What sending signs in with, where it isn't `credential`.
    pub(crate) smtp_credential: Option<Credential>,
    caps: Caps,
    /// The folder selected, and whether for writing.
    selected: Option<(String, bool)>,
}

#[derive(Default)]
struct Caps {
    moves: bool,
    uidplus: bool,
    idle: bool,
}

struct XOAuth2(String);

impl imap::Authenticator for XOAuth2 {
    type Response = String;
    fn process(&self, _: &[u8]) -> Self::Response {
        self.0.clone()
    }
}

/// What a folder's last sync left.
#[derive(Default, Serialize, Deserialize)]
struct State {
    validity: u32,
}

fn imap_error(e: imap::Error) -> Error {
    match e {
        imap::Error::Io(e) => network(e),
        imap::Error::No(no) => server(format!("The mail server said no: {}", no.information)),
        imap::Error::Bad(bad) => server(format!(
            "The mail server didn't understand: {}",
            bad.information
        )),
        e => server(e),
    }
}

/// The server id of a message's copy in `folder`.
pub fn remote_id(folder: &str, validity: u32, uid: u32) -> String {
    format!("{folder}\u{1f}{validity}\u{1f}{uid}")
}

/// The folder and UID in a server id.
pub fn parse_remote(remote: &str) -> Option<(&str, u32)> {
    let mut parts = remote.rsplitn(3, '\u{1f}');
    let uid = parts.next()?.parse().ok()?;
    let _validity = parts.next()?;
    Some((parts.next()?, uid))
}

impl Imap {
    pub fn connect(account: &Account, credential: Credential) -> Result<Imap> {
        let Protocol::Imap { imap, smtp, login } = &account.protocol else {
            return Err(Error::invalid("not an IMAP account"));
        };
        let user = login.clone().unwrap_or_else(|| account.email.clone());
        let client = ClientBuilder::new(&imap.host, imap.port)
            .mode(match imap.security {
                Security::Tls => ConnectionMode::Tls,
                Security::StartTls => ConnectionMode::StartTls,
                Security::Plain => ConnectionMode::Plaintext,
            })
            // A bridge on this computer, such as Proton's, signs with its own
            // certificate; nothing leaves the machine.
            .danger_skip_tls_verify(imap.is_local())
            .connect()
            .map_err(|e| match e {
                imap::Error::Io(io)
                    if imap.is_local() && io.kind() == std::io::ErrorKind::ConnectionRefused =>
                {
                    network(format!(
                        "Nothing answers on this computer's port {}. If this is Proton Mail \
                         Bridge, open it and check it's signed in.",
                        imap.port
                    ))
                }
                e => imap_error(e),
            })?;
        let session = match &credential {
            Credential::Password(password) => {
                client.login(&user, password).map_err(|(e, _)| auth(e))?
            }
            Credential::Bearer(token) => client
                .authenticate("XOAUTH2", &XOAuth2(crate::oauth::xoauth2(&user, token)))
                .map_err(|(e, _)| auth(e))?,
        };
        let mut this = Imap {
            session,
            account: account.clone(),
            smtp: smtp.clone(),
            user,
            credential,
            smtp_credential: None,
            caps: Caps::default(),
            selected: None,
        };
        if let Ok(caps) = this.session.capabilities() {
            this.caps = Caps {
                moves: caps.has_str("MOVE"),
                uidplus: caps.has_str("UIDPLUS"),
                idle: caps.has_str("IDLE"),
            };
        }
        Ok(this)
    }

    fn select(&mut self, folder: &str, write: bool) -> Result<imap::types::Mailbox> {
        let mailbox = if write {
            self.session.select(folder)
        } else {
            self.session.examine(folder)
        }
        .map_err(imap_error)?;
        self.selected = Some((folder.to_string(), write));
        Ok(mailbox)
    }

    fn folders(&mut self) -> Result<Vec<RemoteMailbox>> {
        let names = self.session.list(Some(""), Some("*")).map_err(imap_error)?;
        Ok(tidy(
            names
                .iter()
                .filter(|n| !n.attributes().contains(&NameAttribute::NoSelect))
                .map(|n| {
                    let delimiter = n.delimiter().unwrap_or("/");
                    let path = decode_utf7(n.name()).replace(delimiter, "/");
                    let name = path.rsplit('/').next().unwrap_or(&path).to_string();
                    RemoteMailbox {
                        remote: n.name().to_string(),
                        role: role_of(n.name(), &name, n.attributes()),
                        name,
                        path,
                        is_label: false,
                        color: None,
                    }
                })
                .collect(),
        ))
    }

    fn sync_folder(
        &mut self,
        store: &Store,
        mailbox: MailboxId,
        folder: &str,
        first_account_sync: bool,
        progress: &mut dyn FnMut(),
        wanted: &mut Vec<(u32, MessageId)>,
    ) -> Result<Vec<MessageId>> {
        let account = self.account.id.clone();
        let selected = self.select(folder, false)?;
        let validity = selected.uid_validity.unwrap_or(0);
        let saved: State = store
            .sync_state(&account, Some(mailbox))?
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        if saved.validity != 0 && saved.validity != validity {
            // The server renumbered the folder: its UIDs mean nothing now.
            for (_, id) in store.uids(mailbox)? {
                store.remove_from(id, mailbox)?;
            }
        }
        let known: HashMap<u32, MessageId> = store.uids(mailbox)?.into_iter().collect();
        let mut new = Vec::new();
        if selected.exists == 0 {
            for id in known.values() {
                store.remove_from(*id, mailbox)?;
            }
        } else {
            // What changed among the messages already here.
            if let (Some(&low), Some(&high)) = (known.keys().min(), known.keys().max()) {
                let fetched = self
                    .session
                    .uid_fetch(format!("{low}:{high}"), "(UID FLAGS)")
                    .map_err(imap_error)?;
                let mut present = HashSet::new();
                store.batch(|store| {
                    for f in fetched.iter() {
                        let Some(uid) = f.uid else { continue };
                        present.insert(uid);
                        if let Some(&id) = known.get(&uid) {
                            let flags = flags_of(f.flags());
                            if store.flags(id)? != flags {
                                store.set_flags(id, flags)?;
                            }
                        }
                    }
                    for (uid, id) in &known {
                        if !present.contains(uid) {
                            store.remove_from(*id, mailbox)?;
                        }
                    }
                    Ok(())
                })?;
            }
            // What arrived.
            let query = "(UID FLAGS RFC822.SIZE INTERNALDATE BODY.PEEK[HEADER])";
            let fetched = match known.keys().max() {
                Some(high) => self.session.uid_fetch(format!("{}:*", high + 1), query),
                None => {
                    let from = selected
                        .exists
                        .saturating_sub(super::FIRST_SYNC as u32 - 1)
                        .max(1);
                    self.session.fetch(format!("{from}:*"), query)
                }
            }
            .map_err(imap_error)?;
            let high = known.keys().max().copied().unwrap_or(0);
            let mut arrived: Vec<(u32, Incoming)> = fetched
                .iter()
                .filter_map(|f| {
                    let uid = f.uid.filter(|&uid| uid > high)?;
                    Some((
                        uid,
                        Incoming {
                            remote: remote_id(folder, validity, uid),
                            raw: f.header().unwrap_or_default().to_vec(),
                            complete: false,
                            flags: flags_of(f.flags()),
                            mailboxes: vec![(mailbox, Some(uid))],
                            thread: None,
                            received: f.internal_date().map(|d| d.timestamp()),
                            size: f.size.unwrap_or(0) as usize,
                            preview: None,
                        },
                    ))
                })
                .collect();
            arrived.sort_by_key(|(uid, _)| std::cmp::Reverse(*uid));
            // Headers first, so the folder shows while bodies download: a
            // bridge such as Proton's decrypts each body, which takes a while.
            let mut saved = Vec::new();
            store.batch(|store| {
                for (uid, incoming) in &arrived {
                    let fresh = store.by_remote(&account, &incoming.remote)?.is_none();
                    let id = store.upsert(&account, incoming)?;
                    saved.push((*uid, id));
                    if fresh && !first_account_sync && !incoming.flags.seen {
                        new.push(id);
                    }
                }
                Ok(())
            })?;
            if !saved.is_empty() {
                progress();
            }
            // The newest arrive whole, once every folder's headers are in.
            wanted.extend(saved.into_iter().take(super::BODIES_UP_FRONT));
        }
        // A move whose new UID wasn't found arrives above as its own copy.
        if store.pending(&account)?.is_empty() {
            for id in store.unconfirmed(mailbox)? {
                store.remove_from(id, mailbox)?;
            }
        }
        store.set_sync_state(
            &account,
            Some(mailbox),
            &serde_json::to_string(&State { validity }).unwrap_or_default(),
        )?;
        Ok(new)
    }

    /// Downloads whole messages already in the store as headers.
    fn fetch_bodies(
        &mut self,
        store: &Store,
        folder: &str,
        wanted: &[(u32, MessageId)],
    ) -> Result<()> {
        self.select(folder, false)?;
        for chunk in wanted.chunks(20) {
            let uids: Vec<String> = chunk.iter().map(|(uid, _)| uid.to_string()).collect();
            let fetched = self
                .session
                .uid_fetch(uids.join(","), "(UID BODY.PEEK[])")
                .map_err(imap_error)?;
            for f in fetched.iter() {
                let (Some(uid), Some(body)) = (f.uid, f.body()) else {
                    continue;
                };
                if let Some((_, id)) = chunk.iter().find(|(u, _)| *u == uid) {
                    store.set_raw(*id, body)?;
                }
            }
        }
        Ok(())
    }

    /// The folder and UID of a message's copy.
    fn locate(store: &Store, message: MessageId) -> Result<(String, u32)> {
        let (_, remote) = store.remote(message)?;
        parse_remote(&remote)
            .map(|(folder, uid)| (folder.to_string(), uid))
            .ok_or_else(|| Error::not_found("That message isn't on the server yet."))
    }

    fn folder(store: &Store, mailbox: MailboxId) -> Result<String> {
        Ok(store.mailbox(mailbox)?.remote)
    }

    fn expunge(&mut self, uid: u32) -> Result<()> {
        self.session
            .uid_store(uid.to_string(), "+FLAGS.SILENT (\\Deleted)")
            .map_err(imap_error)?;
        if self.caps.uidplus {
            self.session
                .uid_expunge(uid.to_string())
                .map_err(imap_error)?;
        } else {
            self.session.expunge().map_err(imap_error)?;
        }
        Ok(())
    }

    /// The UID a message with this Message-ID has in the selected folder.
    fn find(&mut self, message_id: &str) -> Result<Option<u32>> {
        let id = message_id.replace('"', "");
        let found = self
            .session
            .uid_search(format!("HEADER Message-ID \"{id}\""))
            .map_err(imap_error)?;
        Ok(found.into_iter().max())
    }

    fn move_message(&mut self, store: &Store, message: MessageId, to: MailboxId) -> Result<()> {
        let (from_folder, uid) = Imap::locate(store, message)?;
        let to_folder = Imap::folder(store, to)?;
        if from_folder == to_folder {
            return Ok(());
        }
        let message_id = store
            .message(message)?
            .and_then(|m| m.message_id)
            .or_else(|| {
                let (raw, _) = store.raw(message).ok()?;
                crate::mime::parse(&raw)?.message_id
            });
        self.select(&from_folder, true)?;
        if self.caps.moves {
            self.session
                .uid_mv(uid.to_string(), &to_folder)
                .map_err(imap_error)?;
        } else {
            self.session
                .uid_copy(uid.to_string(), &to_folder)
                .map_err(imap_error)?;
            self.expunge(uid)?;
        }
        // Find the copy's new UID, so the message keeps its row.
        let selected = self.select(&to_folder, false)?;
        if let Some(message_id) = message_id
            && let Some(new_uid) = self.find(&message_id)?
        {
            let validity = selected.uid_validity.unwrap_or(0);
            store.rename_remote(message, &remote_id(&to_folder, validity, new_uid))?;
            store.add_to(message, to, Some(new_uid))?;
        }
        Ok(())
    }

    fn change_flags(&mut self, store: &Store, message: MessageId, set: &FlagChange) -> Result<()> {
        let (folder, uid) = Imap::locate(store, message)?;
        self.select(&folder, true)?;
        for (flag, on) in [
            ("\\Seen", set.seen),
            ("\\Flagged", set.flagged),
            ("\\Answered", set.answered),
            ("$Forwarded", set.forwarded),
        ] {
            if let Some(on) = on {
                let sign = if on { '+' } else { '-' };
                self.session
                    .uid_store(uid.to_string(), format!("{sign}FLAGS.SILENT ({flag})"))
                    .map_err(imap_error)?;
            }
        }
        Ok(())
    }
}

fn auth(e: imap::Error) -> Error {
    match e {
        imap::Error::No(no) => Error::new(
            ErrorCode::Auth,
            format!("The mail server refused the sign-in: {}", no.information),
        ),
        e => imap_error(e),
    }
}

fn flags_of(flags: &[Flag]) -> Flags {
    let mut out = Flags::default();
    for flag in flags {
        match flag {
            Flag::Seen => out.seen = true,
            Flag::Flagged => out.flagged = true,
            Flag::Answered => out.answered = true,
            Flag::Draft => out.draft = true,
            Flag::Custom(name) if name.eq_ignore_ascii_case("$Forwarded") => out.forwarded = true,
            _ => {}
        }
    }
    out
}

/// The folders worth keeping, as the user should see them.
///
/// - A Starred folder is left out: starring is a flag, and the Starred view
///   reads it from every folder.
/// - All Mail is left out where an Archive folder holds what's archived, as
///   with Proton Mail Bridge, so each message isn't fetched twice. Gmail
///   over IMAP keeps it, since its archive is All Mail.
/// - Proton Mail Bridge nests the user's folders under `Folders/` and their
///   labels, which are copies, under `Labels/`: they show without the prefix,
///   and the labels as labels.
fn tidy(folders: Vec<RemoteMailbox>) -> Vec<RemoteMailbox> {
    let archive = folders.iter().any(|f| f.role == Role::Archive);
    folders
        .into_iter()
        .filter(|f| f.role != Role::Starred && !(archive && f.role == Role::All))
        .map(|mut f| {
            for (prefix, label) in [("Folders/", false), ("Labels/", true)] {
                if let Some(rest) = f.path.strip_prefix(prefix)
                    && f.role == Role::Custom
                {
                    f.path = rest.to_string();
                    f.is_label = label;
                }
            }
            f
        })
        .collect()
}

/// A folder's role, from its SPECIAL-USE attribute or, failing that, the
/// names servers give them.
fn role_of(remote: &str, name: &str, attributes: &[NameAttribute]) -> Role {
    for attribute in attributes {
        let role = match attribute {
            NameAttribute::All => Role::All,
            NameAttribute::Archive => Role::Archive,
            NameAttribute::Drafts => Role::Drafts,
            NameAttribute::Flagged => Role::Starred,
            NameAttribute::Junk => Role::Junk,
            NameAttribute::Sent => Role::Sent,
            NameAttribute::Trash => Role::Trash,
            _ => continue,
        };
        return role;
    }
    if remote.eq_ignore_ascii_case("INBOX") {
        return Role::Inbox;
    }
    match name.to_ascii_lowercase().as_str() {
        "sent" | "sent items" | "sent messages" | "sent mail" => Role::Sent,
        "drafts" | "draft" => Role::Drafts,
        "trash" | "deleted items" | "deleted messages" | "bin" => Role::Trash,
        "junk" | "spam" | "junk e-mail" | "junk email" | "bulk mail" => Role::Junk,
        "archive" | "archives" => Role::Archive,
        "all mail" => Role::All,
        "starred" | "flagged" => Role::Starred,
        "important" => Role::Important,
        _ => Role::Custom,
    }
}

/// IMAP's modified UTF-7 (RFC 3501 §5.1.3), as folder names are sent.
pub fn decode_utf7(name: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut rest = name;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let Some(end) = rest.find('-') else {
            out.push('&');
            out.push_str(rest);
            return out;
        };
        let encoded = &rest[..end];
        rest = &rest[end + 1..];
        if encoded.is_empty() {
            out.push('&');
            continue;
        }
        let b64 = encoded.replace(',', "/");
        let Ok(bytes) =
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.trim_end_matches('='))
        else {
            out.push('&');
            out.push_str(encoded);
            out.push('-');
            continue;
        };
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        out.push_str(&String::from_utf16_lossy(&units));
    }
    out.push_str(rest);
    out
}

/// A folder name as IMAP's modified UTF-7.
pub fn encode_utf7(name: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        out.push('&');
        out.push_str(
            &base64::engine::general_purpose::STANDARD_NO_PAD
                .encode(bytes)
                .replace('/', ","),
        );
        out.push('-');
        pending.clear();
    };
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

impl Backend for Imap {
    fn sync(&mut self, store: &Store, progress: &mut dyn FnMut()) -> Result<Report> {
        let account = self.account.id.clone();
        let first = store.mailboxes(Some(&account))?.is_empty();
        let mailboxes = store.set_mailboxes(&account, &self.folders()?)?;
        progress();
        let mut report = Report::default();
        // The inbox first: it's what the user is waiting on.
        let mut order: Vec<_> = mailboxes.iter().collect();
        order.sort_by_key(|m| m.role != Role::Inbox);
        let mut bodies = Vec::new();
        for mailbox in order {
            let mut wanted = Vec::new();
            match self.sync_folder(
                store,
                mailbox.id,
                &mailbox.remote,
                first,
                progress,
                &mut wanted,
            ) {
                Ok(new) => report.new.extend(new),
                // One folder the server won't open shouldn't stop the rest.
                Err(e) if e.code == ErrorCode::Server => {
                    eprintln!("monomail: {}: {}", mailbox.path, e.message);
                }
                Err(e) => return Err(e),
            }
            if !wanted.is_empty() {
                bodies.push((mailbox.remote.clone(), wanted));
            }
        }
        // Then the newest bodies, inbox first, so they read at once and
        // offline. A bridge such as Proton's decrypts each one, which takes
        // a while; the rest download when opened or in the background.
        for (folder, wanted) in bodies {
            if let Err(e) = self.fetch_bodies(store, &folder, &wanted) {
                if e.code != ErrorCode::Server {
                    return Err(e);
                }
                eprintln!("monomail: {folder}: {}", e.message);
            }
            progress();
        }
        Ok(report)
    }

    fn fetch(&mut self, store: &Store, message: MessageId) -> Result<()> {
        let (folder, uid) = Imap::locate(store, message)?;
        self.select(&folder, false)?;
        let fetched = self
            .session
            .uid_fetch(uid.to_string(), "(UID BODY.PEEK[])")
            .map_err(imap_error)?;
        let body = fetched
            .iter()
            .find(|f| f.uid == Some(uid))
            .and_then(|f| f.body())
            .ok_or_else(|| Error::not_found("The message is no longer on the server."))?;
        store.set_raw(message, body)
    }

    fn apply(&mut self, store: &Store, op: &Op) -> Result<()> {
        match op {
            Op::Flags { message, set } => self.change_flags(store, *message, set),
            Op::Move { message, to, .. } => self.move_message(store, *message, *to),
            Op::Label {
                message,
                mailbox,
                add: true,
            } => {
                let (folder, uid) = Imap::locate(store, *message)?;
                let to = Imap::folder(store, *mailbox)?;
                self.select(&folder, false)?;
                self.session
                    .uid_copy(uid.to_string(), &to)
                    .map_err(imap_error)
            }
            // A folder holds its own copy, which the copy's own row removes.
            Op::Label { add: false, .. } => Ok(()),
            Op::Destroy { message } => {
                let (folder, uid) = Imap::locate(store, *message)?;
                self.select(&folder, true)?;
                self.expunge(uid)
            }
            Op::Append {
                mailbox,
                raw_from_outbox,
                draft,
            } => {
                let raw = match (raw_from_outbox, draft) {
                    (Some(out), _) => store.outgoing(*out)?.raw,
                    _ => return Ok(()),
                };
                let target = store.mailbox(*mailbox)?;
                let mut append = self.session.append(&target.remote, &raw);
                append.flag(Flag::Seen);
                if target.role == Role::Drafts {
                    append.flag(Flag::Draft);
                }
                append.finish().map_err(imap_error)?;
                Ok(())
            }
            Op::CreateMailbox { name } => {
                self.session.create(encode_utf7(name)).map_err(imap_error)
            }
            Op::RenameMailbox { mailbox, name } => {
                let from = Imap::folder(store, *mailbox)?;
                self.session
                    .rename(from, encode_utf7(name))
                    .map_err(imap_error)
            }
            Op::DeleteMailbox { mailbox } => {
                let folder = Imap::folder(store, *mailbox)?;
                self.session.delete(folder).map_err(imap_error)
            }
        }
    }

    fn send(&mut self, _: &Store, raw: &[u8], envelope: &Envelope) -> Result<Filed> {
        // Gmail and Outlook file what goes out through their SMTP in Sent.
        let files = matches!(
            self.smtp.host.as_str(),
            "smtp.gmail.com" | "smtp.office365.com"
        );
        let credential = self.smtp_credential.as_ref().unwrap_or(&self.credential);
        smtp::send(&self.smtp, &self.user, credential, raw, envelope)?;
        Ok(if files { Filed::ByServer } else { Filed::No })
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool> {
        if !self.caps.idle {
            #[expect(
                clippy::disallowed_methods,
                reason = "a server without IDLE is polled, on the sync's own thread"
            )]
            std::thread::sleep(timeout.min(Duration::from_secs(120)));
            return Ok(false);
        }
        if self
            .selected
            .as_ref()
            .is_none_or(|(f, _)| !f.eq_ignore_ascii_case("INBOX"))
        {
            self.select("INBOX", false)?;
        }
        // Servers drop an IDLE after 30 minutes; RFC 2177 says renew before.
        let outcome = self
            .session
            .idle()
            .timeout(timeout.min(Duration::from_secs(25 * 60)))
            .keepalive(false)
            .wait_while(imap::extensions::idle::stop_on_any)
            .map_err(imap_error)?;
        Ok(outcome == WaitOutcome::MailboxChanged)
    }

    fn labels(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_round_trip_through_modified_utf7() {
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_utf7("A &- B"), "A & B");
        for name in ["Entwürfe", "日本語", "A & B", "Plain", "😀 Fun"] {
            assert_eq!(decode_utf7(&encode_utf7(name)), name);
        }
        assert_eq!(encode_utf7("Entwürfe"), "Entw&APw-rfe");
    }

    #[test]
    fn roles_come_from_special_use_then_names() {
        assert_eq!(role_of("INBOX", "INBOX", &[]), Role::Inbox);
        assert_eq!(
            role_of("[Gmail]/Sent Mail", "Sent Mail", &[NameAttribute::Sent]),
            Role::Sent
        );
        assert_eq!(role_of("Deleted Items", "Deleted Items", &[]), Role::Trash);
        assert_eq!(role_of("Receipts", "Receipts", &[]), Role::Custom);
    }

    #[test]
    fn proton_bridge_folders_show_as_proton_shows_them() {
        let folder = |remote: &str, role: Role| RemoteMailbox {
            remote: remote.into(),
            name: remote.rsplit('/').next().unwrap().into(),
            path: remote.into(),
            role,
            is_label: false,
            color: None,
        };
        let tidied = tidy(vec![
            folder("INBOX", Role::Inbox),
            folder("Archive", Role::Archive),
            folder("All Mail", Role::All),
            folder("Starred", Role::Starred),
            folder("Folders/Receipts", Role::Custom),
            folder("Labels/Travel", Role::Custom),
        ]);
        let shown: Vec<(&str, &str, bool)> = tidied
            .iter()
            .map(|f| (f.remote.as_str(), f.path.as_str(), f.is_label))
            .collect();
        assert_eq!(
            shown,
            [
                ("INBOX", "INBOX", false),
                ("Archive", "Archive", false),
                ("Folders/Receipts", "Receipts", false),
                ("Labels/Travel", "Travel", true),
            ]
        );
        // Gmail over IMAP: All Mail is the archive, so it stays.
        let gmail = tidy(vec![
            folder("INBOX", Role::Inbox),
            folder("[Gmail]/All Mail", Role::All),
        ]);
        assert_eq!(gmail.len(), 2);
    }

    #[test]
    fn server_ids_hold_folder_and_uid() {
        let id = remote_id("Work/Q3", 7, 42);
        assert_eq!(parse_remote(&id), Some(("Work/Q3", 42)));
        assert_eq!(parse_remote("x"), None);
    }

    #[test]
    fn flags_map_to_system_and_forwarded() {
        let flags = flags_of(&[Flag::Seen, Flag::Custom("$Forwarded".into())]);
        assert!(flags.seen && flags.forwarded && !flags.flagged);
    }
}
