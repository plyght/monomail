//! Gmail's own API. A message's server id is Gmail's message id, and its
//! mailboxes are its labels, plus a synthetic All Mail for every message
//! outside Spam and Trash. Syncs follow Gmail's history id.

use super::{BODIES_UP_FRONT, Backend, Credential, FIRST_SYNC, Filed, Report, http, network};
use crate::accounts::Account;
use crate::mime;
use crate::model::{AccountId, Flags, MailboxId, MessageId, Role};
use crate::store::{Envelope, Incoming, Op, RemoteMailbox, Store};
use crate::{Error, ErrorCode, Result};
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

const API: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const BATCH: &str = "https://gmail.googleapis.com/batch/gmail/v1";
const BOUNDARY: &str = "monomail_batch_boundary";
/// The remote id of the synthetic All Mail.
const ALL: &str = "ALL";
/// The most a response body may be: a 25 MB message in base64, many times.
const BODY_LIMIT: u64 = 512 * 1024 * 1024;
/// How many gets go in one batch request: fewer for whole messages.
const RAW_CHUNK: usize = 10;
const CHUNK: usize = 50;
/// How long `wait` waits before the next poll.
const POLL: Duration = Duration::from_secs(60);

const RAW: &str = "format=raw";
const MINIMAL: &str = "format=minimal";
const METADATA_HEADERS: [&str; 14] = [
    "From",
    "To",
    "Cc",
    "Bcc",
    "Reply-To",
    "Subject",
    "Date",
    "Message-ID",
    "In-Reply-To",
    "References",
    "List-Id",
    "List-Unsubscribe",
    "List-Unsubscribe-Post",
    "Content-Type",
];

/// Gmail's base64url, with or without padding.
const B64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

pub struct Gmail {
    account: AccountId,
    token: String,
    agent: ureq::Agent,
}

impl Gmail {
    pub fn connect(account: &Account, credential: Credential) -> Result<Gmail> {
        let token = match credential {
            Credential::Bearer(token) => token,
            Credential::Password(_) => {
                return Err(Error::new(
                    ErrorCode::Auth,
                    "Gmail's API needs Google sign-in. To use a password, add the account over IMAP with an app password.",
                ));
            }
        };
        let gmail = Gmail {
            account: account.id.clone(),
            token,
            agent: http(),
        };
        gmail.api::<Profile>(Method::Get, "profile", None)?;
        Ok(gmail)
    }

    // HTTP

    fn request(
        &self,
        method: Method,
        url: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<(u16, Option<String>, Vec<u8>)> {
        let auth = format!("Bearer {}", self.token);
        let result = match method {
            Method::Get => self.agent.get(url).header("Authorization", &auth).call(),
            Method::Delete => self.agent.delete(url).header("Authorization", &auth).call(),
            Method::Post | Method::Patch => {
                let builder = match method {
                    Method::Patch => self.agent.patch(url),
                    _ => self.agent.post(url),
                }
                .header("Authorization", &auth);
                match body {
                    Some((content_type, bytes)) => {
                        builder.content_type(content_type).send(&bytes[..])
                    }
                    None => builder.send_empty(),
                }
            }
        };
        let mut response = result.map_err(network)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .map(String::from);
        let bytes = response
            .body_mut()
            .with_config()
            .limit(BODY_LIMIT)
            .read_to_vec()
            .map_err(network)?;
        Ok((status, content_type, bytes))
    }

    /// Calls `path` under the user's API root and parses the JSON reply.
    fn api<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let bytes = self.api_bytes(method, path, body)?;
        let bytes = if bytes.iter().all(u8::is_ascii_whitespace) {
            &b"{}"[..]
        } else {
            &bytes[..]
        };
        serde_json::from_slice(bytes).map_err(|e| {
            Error::new(
                ErrorCode::Server,
                format!("Gmail sent something unexpected: {e}"),
            )
        })
    }

    fn api_bytes(&self, method: Method, path: &str, body: Option<Value>) -> Result<Vec<u8>> {
        let url = format!("{API}/{path}");
        let body = body.map(|v| {
            (
                "application/json",
                serde_json::to_vec(&v).unwrap_or_default(),
            )
        });
        let (status, _, bytes) = self.request(method, &url, body)?;
        check(status, &bytes)?;
        Ok(bytes)
    }

    /// One message, or None when it's gone.
    fn get_message(&self, id: &str, query: &str) -> Result<Option<Message>> {
        match self.api::<Message>(Method::Get, &format!("messages/{id}?{query}"), None) {
            Ok(message) => Ok(Some(message)),
            Err(e) if e.code == ErrorCode::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Several messages in one batch request, each Some or None when gone.
    /// Parts the batch couldn't answer are fetched one at a time.
    fn get_messages(&self, ids: &[String], query: &str) -> Result<Vec<(String, Option<Message>)>> {
        if ids.len() <= 1 {
            return ids
                .iter()
                .map(|id| Ok((id.clone(), self.get_message(id, query)?)))
                .collect();
        }
        let paths: Vec<String> = ids
            .iter()
            .map(|id| format!("/gmail/v1/users/me/messages/{id}?{query}"))
            .collect();
        let body = batch_body(BOUNDARY, &paths);
        let content_type = format!("multipart/mixed; boundary={BOUNDARY}");
        let (status, reply_type, bytes) = self.request(
            Method::Post,
            BATCH,
            Some((&content_type, body.into_bytes())),
        )?;
        check(status, &bytes)?;
        let mut got: Vec<Option<Option<Message>>> = (0..ids.len()).map(|_| None).collect();
        for part in parse_batch(reply_type.as_deref().unwrap_or(""), &bytes) {
            let Some(slot) = part.index.and_then(|i| got.get_mut(i)) else {
                continue;
            };
            match part.status {
                200..=299 => {
                    if let Ok(message) = serde_json::from_slice::<Message>(&part.body) {
                        *slot = Some(Some(message));
                    }
                }
                404 => *slot = Some(None),
                // Rate limits and server trouble: retried one by one below.
                403 | 429 | 500..=599 => {}
                status => return Err(api_error(status, &part.body)),
            }
        }
        ids.iter()
            .zip(got)
            .map(|(id, slot)| match slot {
                Some(message) => Ok((id.clone(), message)),
                None => Ok((id.clone(), self.get_message(id, query)?)),
            })
            .collect()
    }

    fn modify(&self, id: &str, add: &[&str], remove: &[&str]) -> Result<()> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        self.api_bytes(
            Method::Post,
            &format!("messages/{id}/modify"),
            Some(json!({ "addLabelIds": add, "removeLabelIds": remove })),
        )?;
        Ok(())
    }

    // Sync

    /// Lists the labels into the store, and returns label id to mailbox.
    fn refresh_mailboxes(&self, store: &Store) -> Result<HashMap<String, MailboxId>> {
        let reply: LabelList = self.api(Method::Get, "labels", None)?;
        let mailboxes = store.set_mailboxes(&self.account, &remote_mailboxes(&reply.labels))?;
        Ok(mailboxes.into_iter().map(|m| (m.remote, m.id)).collect())
    }

    /// The ids of the newest `limit` messages, Spam and Trash included.
    fn list_ids(&self, limit: usize) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        let mut page: Option<String> = None;
        while ids.len() < limit {
            let mut path = format!(
                "messages?includeSpamTrash=true&maxResults={}",
                (limit - ids.len()).min(500)
            );
            if let Some(token) = &page {
                path.push_str(&format!("&pageToken={}", encode(token)));
            }
            let reply: ListResponse = self.api(Method::Get, &path, None)?;
            ids.extend(reply.messages.into_iter().map(|m| m.id));
            match reply.next_page_token {
                Some(token) if !token.is_empty() => page = Some(token),
                _ => break,
            }
        }
        ids.truncate(limit);
        Ok(ids)
    }

    /// Fetches `ids` in batches and saves each batch; returns the messages
    /// that are new to the store and arrived rather than were written here.
    fn fetch_and_save(
        &self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        ids: &[String],
        query: &str,
        chunk: usize,
    ) -> Result<Vec<MessageId>> {
        let mut arrived = Vec::new();
        for ids in ids.chunks(chunk.max(1)) {
            let messages = self.get_messages(ids, query)?;
            store.batch(|store| {
                for (id, message) in &messages {
                    match message {
                        Some(message) => {
                            if let Some(new) = save(store, &self.account, boxes, message)?
                                && is_arrival(&message.label_ids)
                            {
                                arrived.push(new);
                            }
                        }
                        None => {
                            if let Some(gone) = store.by_remote(&self.account, id)? {
                                store.forget(gone)?;
                            }
                        }
                    }
                }
                Ok(())
            })?;
        }
        Ok(arrived)
    }

    /// Fetches what's new or unknown, bodies for the newest; ids come newest first.
    fn fetch_unknown(
        &self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        ids: &[String],
    ) -> Result<Vec<MessageId>> {
        let split = ids.len().min(BODIES_UP_FRONT);
        let mut new = self.fetch_and_save(store, boxes, &ids[..split], RAW, RAW_CHUNK)?;
        new.extend(self.fetch_and_save(store, boxes, &ids[split..], &metadata_query(), CHUNK)?);
        Ok(new)
    }

    /// Reads the newest messages afresh and checks every other stored one is
    /// still there, for a first sync or once the history has expired.
    fn full_sync(&self, store: &Store, boxes: &HashMap<String, MailboxId>) -> Result<()> {
        let profile: Profile = self.api(Method::Get, "profile", None)?;
        let ids = self.list_ids(FIRST_SYNC)?;
        let mut known = Vec::new();
        let mut unknown = Vec::new();
        for id in &ids {
            if store.by_remote(&self.account, id)?.is_some() {
                known.push(id.clone());
            } else {
                unknown.push(id.clone());
            }
        }
        self.fetch_unknown(store, boxes, &unknown)?;
        self.fetch_and_save(store, boxes, &known, MINIMAL, CHUNK)?;
        let listed: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let mut rest = BTreeSet::new();
        for mailbox in store.mailboxes(Some(&self.account))? {
            for (remote, _) in store.remotes_in(mailbox.id)? {
                if !listed.contains(remote.as_str()) {
                    rest.insert(remote);
                }
            }
        }
        let rest: Vec<String> = rest.into_iter().collect();
        self.fetch_and_save(store, boxes, &rest, MINIMAL, CHUNK)?;
        store.set_sync_state(&self.account, None, &profile.history_id)
    }

    /// Applies the history since `start`; None when it has expired.
    fn history_sync(
        &self,
        store: &Store,
        boxes: &HashMap<String, MailboxId>,
        start: &str,
    ) -> Result<Option<Vec<MessageId>>> {
        let mut records = Vec::new();
        let mut page: Option<String> = None;
        let mut latest: Option<String> = None;
        loop {
            let mut path = format!(
                "history?startHistoryId={}&maxResults=500&historyTypes=messageAdded&historyTypes=messageDeleted\
                 &historyTypes=labelAdded&historyTypes=labelRemoved",
                encode(start)
            );
            if let Some(token) = &page {
                path.push_str(&format!("&pageToken={}", encode(token)));
            }
            let reply: HistoryResponse = match self.api(Method::Get, &path, None) {
                Ok(reply) => reply,
                Err(e) if matches!(e.code, ErrorCode::NotFound | ErrorCode::Invalid) => {
                    return Ok(None);
                }
                Err(e) => return Err(e),
            };
            records.extend(reply.history);
            if reply.history_id.is_some() {
                latest = reply.history_id;
            }
            match reply.next_page_token {
                Some(token) if !token.is_empty() => page = Some(token),
                _ => break,
            }
        }
        let changes = changes(&records);
        store.batch(|store| {
            for id in &changes.deleted {
                if let Some(gone) = store.by_remote(&self.account, id)? {
                    store.forget(gone)?;
                }
            }
            Ok(())
        })?;
        let mut unknown = Vec::new();
        let mut touched = Vec::new();
        for id in changes.added {
            if store.by_remote(&self.account, &id)?.is_some() {
                touched.push(id);
            } else {
                unknown.push(id);
            }
        }
        for id in changes.touched {
            if store.by_remote(&self.account, &id)?.is_some() {
                touched.push(id);
            }
        }
        // History runs oldest first; bodies go to the newest.
        unknown.reverse();
        let mut new = self.fetch_unknown(store, boxes, &unknown)?;
        new.reverse();
        self.fetch_and_save(store, boxes, &touched, MINIMAL, CHUNK)?;
        let latest = match latest {
            Some(latest) => latest,
            None => {
                self.api::<Profile>(Method::Get, "profile", None)?
                    .history_id
            }
        };
        store.set_sync_state(&self.account, None, &latest)?;
        Ok(Some(new))
    }

    /// The label id of a mailbox, or None for All Mail.
    fn label_of(store: &Store, mailbox: MailboxId) -> Result<(Option<String>, Role)> {
        let mailbox = store.mailbox(mailbox)?;
        let label = (mailbox.remote != ALL).then_some(mailbox.remote);
        Ok((label, mailbox.role))
    }
}

impl Backend for Gmail {
    fn sync(&mut self, store: &Store, _progress: &mut dyn FnMut()) -> Result<Report> {
        let boxes = self.refresh_mailboxes(store)?;
        let new = match store.sync_state(&self.account, None)? {
            Some(start) => match self.history_sync(store, &boxes, &start)? {
                Some(new) => new,
                None => {
                    self.full_sync(store, &boxes)?;
                    Vec::new()
                }
            },
            None => {
                self.full_sync(store, &boxes)?;
                Vec::new()
            }
        };
        Ok(Report { new })
    }

    fn fetch(&mut self, store: &Store, message: MessageId) -> Result<()> {
        let (_, remote) = store.remote(message)?;
        let found = self
            .get_message(&remote, RAW)?
            .ok_or_else(|| Error::not_found("That message is gone from Gmail."))?;
        let raw = found.raw.as_deref().ok_or_else(|| {
            Error::new(
                ErrorCode::Server,
                "Gmail sent the message without its body.",
            )
        })?;
        store.set_raw(message, &decode(raw)?)
    }

    fn apply(&mut self, store: &Store, op: &Op) -> Result<()> {
        match op {
            Op::Flags { message, set } => {
                let (_, id) = store.remote(*message)?;
                let (add, remove) = flag_labels(set.seen, set.flagged);
                self.modify(&id, &add, &remove)
            }
            Op::Move { message, from, to } => {
                let (_, id) = store.remote(*message)?;
                let (from, from_role) = Gmail::label_of(store, *from)?;
                let (to, to_role) = Gmail::label_of(store, *to)?;
                if to_role == Role::Trash {
                    self.api_bytes(Method::Post, &format!("messages/{id}/trash"), None)?;
                    return Ok(());
                }
                let mut remove = Vec::new();
                if from_role == Role::Trash {
                    self.api_bytes(Method::Post, &format!("messages/{id}/untrash"), None)?;
                } else if let Some(from) = &from {
                    remove.push(from.as_str());
                }
                let add: Vec<&str> = to.as_deref().into_iter().collect();
                self.modify(&id, &add, &remove)
            }
            Op::Label {
                message,
                mailbox,
                add,
            } => {
                let (_, id) = store.remote(*message)?;
                let (label, role) = Gmail::label_of(store, *mailbox)?;
                if role == Role::Trash {
                    let action = if *add { "trash" } else { "untrash" };
                    self.api_bytes(Method::Post, &format!("messages/{id}/{action}"), None)?;
                    return Ok(());
                }
                let Some(label) = label else { return Ok(()) };
                if *add {
                    self.modify(&id, &[&label], &[])
                } else {
                    self.modify(&id, &[], &[&label])
                }
            }
            Op::Destroy { message } => {
                let (_, id) = store.remote(*message)?;
                match self.api_bytes(Method::Delete, &format!("messages/{id}"), None) {
                    Err(e) if e.code != ErrorCode::NotFound => Err(e),
                    _ => Ok(()),
                }
            }
            Op::Append {
                mailbox,
                raw_from_outbox,
                draft: _,
            } => {
                // A local draft alone has nothing to upload yet.
                let Some(outbox) = raw_from_outbox else {
                    return Ok(());
                };
                let raw = B64.encode(store.outgoing(*outbox)?.raw);
                let (label, role) = Gmail::label_of(store, *mailbox)?;
                if role == Role::Drafts {
                    self.api_bytes(
                        Method::Post,
                        "drafts",
                        Some(json!({ "message": { "raw": raw } })),
                    )?;
                } else {
                    let labels: Vec<String> = label.into_iter().collect();
                    self.api_bytes(
                        Method::Post,
                        "messages?internalDateSource=dateHeader",
                        Some(json!({ "raw": raw, "labelIds": labels })),
                    )?;
                }
                Ok(())
            }
            Op::CreateMailbox { name } => {
                self.api_bytes(
                    Method::Post,
                    "labels",
                    Some(json!({ "name": name, "labelListVisibility": "labelShow", "messageListVisibility": "show" })),
                )?;
                self.refresh_mailboxes(store).map(drop)
            }
            Op::RenameMailbox { mailbox, name } => {
                let mailbox = store.mailbox(*mailbox)?;
                let name = renamed_path(&mailbox.path, name);
                self.api_bytes(
                    Method::Patch,
                    &format!("labels/{}", mailbox.remote),
                    Some(json!({ "name": name })),
                )?;
                self.refresh_mailboxes(store).map(drop)
            }
            Op::DeleteMailbox { mailbox } => {
                let mailbox = store.mailbox(*mailbox)?;
                match self.api_bytes(Method::Delete, &format!("labels/{}", mailbox.remote), None) {
                    Err(e) if e.code != ErrorCode::NotFound => return Err(e),
                    _ => {}
                }
                self.refresh_mailboxes(store).map(drop)
            }
        }
    }

    fn send(&mut self, _store: &Store, raw: &[u8], envelope: &Envelope) -> Result<Filed> {
        let raw = B64.encode(with_bcc(raw, envelope));
        self.api_bytes(Method::Post, "messages/send", Some(json!({ "raw": raw })))?;
        Ok(Filed::ByServer)
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "Gmail's push needs Pub/Sub, so this backend polls; the sync thread waits here."
    )]
    fn wait(&mut self, timeout: Duration) -> Result<bool> {
        std::thread::sleep(timeout.min(POLL));
        Ok(false)
    }

    fn labels(&self) -> bool {
        true
    }
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
    Patch,
    Delete,
}

// Gmail's JSON

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    #[serde(default)]
    history_id: String,
}

#[derive(Debug, Default, Deserialize)]
struct LabelList {
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Label {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: Option<String>,
    #[serde(default)]
    color: Option<LabelColor>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LabelColor {
    #[serde(default)]
    background_color: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListResponse {
    #[serde(default)]
    messages: Vec<MessageRef>,
    #[serde(default)]
    next_page_token: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessageRef {
    id: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    id: String,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    label_ids: Vec<String>,
    #[serde(default)]
    snippet: Option<String>,
    /// Milliseconds since the epoch, as a string.
    #[serde(default)]
    internal_date: Option<String>,
    #[serde(default)]
    size_estimate: Option<u64>,
    #[serde(default)]
    raw: Option<String>,
    #[serde(default)]
    payload: Option<Payload>,
}

#[derive(Debug, Default, Deserialize)]
struct Payload {
    #[serde(default)]
    headers: Vec<Header>,
}

#[derive(Debug, Default, Deserialize)]
struct Header {
    name: String,
    #[serde(default)]
    value: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HistoryResponse {
    #[serde(default)]
    history: Vec<History>,
    #[serde(default)]
    next_page_token: Option<String>,
    #[serde(default)]
    history_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct History {
    #[serde(default)]
    messages_added: Vec<HistoryMessage>,
    #[serde(default)]
    messages_deleted: Vec<HistoryMessage>,
    #[serde(default)]
    labels_added: Vec<HistoryMessage>,
    #[serde(default)]
    labels_removed: Vec<HistoryMessage>,
}

#[derive(Debug, Default, Deserialize)]
struct HistoryMessage {
    message: MessageRef,
}

// Pure helpers

fn encode(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

fn metadata_query() -> String {
    let mut query = String::from("format=metadata");
    for header in METADATA_HEADERS {
        query.push_str("&metadataHeaders=");
        query.push_str(header);
    }
    query
}

/// An error for a reply Gmail refused, with its message.
fn api_error(status: u16, body: &[u8]) -> Error {
    let value: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let error = &value["error"];
    let message = error["message"]
        .as_str()
        .or_else(|| value["error_description"].as_str())
        .or_else(|| error.as_str())
        .filter(|m| !m.is_empty())
        .map_or_else(
            || format!("Gmail answered {status}."),
            |m| format!("Gmail: {m}"),
        );
    let rate_limited = error["errors"].as_array().is_some_and(|errors| {
        errors.iter().any(|e| {
            matches!(
                e["reason"].as_str(),
                Some("rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded")
            )
        })
    });
    let code = match status {
        403 if rate_limited => ErrorCode::Server,
        401 | 403 => ErrorCode::Auth,
        404 => ErrorCode::NotFound,
        400 => ErrorCode::Invalid,
        _ => ErrorCode::Server,
    };
    Error::new(code, message)
}

fn check(status: u16, body: &[u8]) -> Result<()> {
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(api_error(status, body))
    }
}

/// Decodes Gmail's base64url `raw`.
fn decode(raw: &str) -> Result<Vec<u8>> {
    let clean: String = raw.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    B64.decode(clean).map_err(|e| {
        Error::new(
            ErrorCode::Server,
            format!("Gmail sent a message that doesn't decode: {e}"),
        )
    })
}

/// The mailboxes for Gmail's labels, with the synthetic All Mail.
fn remote_mailboxes(labels: &[Label]) -> Vec<RemoteMailbox> {
    let mut out: Vec<RemoteMailbox> = labels
        .iter()
        .filter_map(|label| {
            let user = label.kind.as_deref() == Some("user");
            if !user {
                let (name, role) = match label.id.as_str() {
                    "INBOX" => ("Inbox", Role::Inbox),
                    "SENT" => ("Sent", Role::Sent),
                    "DRAFT" => ("Drafts", Role::Drafts),
                    "SPAM" => ("Spam", Role::Junk),
                    "TRASH" => ("Trash", Role::Trash),
                    "IMPORTANT" => ("Important", Role::Important),
                    // STARRED and UNREAD are flags; CHAT and CATEGORY_* aren't mailboxes.
                    _ => return None,
                };
                return Some(RemoteMailbox {
                    remote: label.id.clone(),
                    name: name.into(),
                    path: name.into(),
                    role,
                    is_label: false,
                    color: None,
                });
            }
            let path = label.name.trim_matches('/').to_string();
            let name = path.rsplit('/').next().unwrap_or(&path).to_string();
            Some(RemoteMailbox {
                remote: label.id.clone(),
                name,
                path,
                role: Role::Custom,
                is_label: true,
                color: label
                    .color
                    .as_ref()
                    .and_then(|c| c.background_color.clone())
                    .filter(|c| !c.is_empty()),
            })
        })
        .collect();
    out.push(RemoteMailbox {
        remote: ALL.into(),
        name: Role::All.name().into(),
        path: Role::All.name().into(),
        role: Role::All,
        is_label: false,
        color: None,
    });
    out
}

/// A message's flags and mailboxes from its labels.
fn placement(label_ids: &[String], boxes: &HashMap<String, MailboxId>) -> (Flags, Vec<MailboxId>) {
    let has = |label: &str| label_ids.iter().any(|l| l == label);
    let flags = Flags {
        seen: !has("UNREAD"),
        flagged: has("STARRED"),
        draft: has("DRAFT"),
        ..Flags::default()
    };
    let mut mailboxes: Vec<MailboxId> = Vec::new();
    let all = (!has("SPAM") && !has("TRASH")).then_some(ALL);
    for label in label_ids.iter().map(String::as_str).chain(all) {
        if let Some(&id) = boxes.get(label)
            && !mailboxes.contains(&id)
        {
            mailboxes.push(id);
        }
    }
    (flags, mailboxes)
}

/// Whether a new message came in, rather than being written or sent here.
fn is_arrival(label_ids: &[String]) -> bool {
    !label_ids.iter().any(|l| l == "DRAFT" || l == "SENT")
}

/// A header-only message from a metadata reply's headers.
fn header_block(headers: &[Header]) -> Vec<u8> {
    let mut out = String::new();
    for header in headers {
        let name = header.name.trim();
        if name.is_empty() || name.contains(|c: char| c == ':' || c.is_whitespace()) {
            continue;
        }
        let value = header.value.replace(['\r', '\n'], " ");
        out.push_str(&format!("{name}: {}\r\n", value.trim()));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// What the store gets for a Gmail message: its body if it came with one,
/// else its headers, else nothing but its labels.
fn incoming(message: &Message, boxes: &HashMap<String, MailboxId>) -> Result<Incoming> {
    let (flags, mailboxes) = placement(&message.label_ids, boxes);
    let (raw, complete) = match (&message.raw, &message.payload) {
        (Some(raw), _) => (decode(raw)?, true),
        (None, Some(payload)) => (header_block(&payload.headers), false),
        (None, None) => (Vec::new(), false),
    };
    Ok(Incoming {
        remote: message.id.clone(),
        raw,
        complete,
        flags,
        mailboxes: mailboxes.into_iter().map(|m| (m, None)).collect(),
        thread: message.thread_id.clone(),
        received: message
            .internal_date
            .as_deref()
            .and_then(|d| d.parse::<i64>().ok())
            .map(|ms| ms / 1000),
        size: message.size_estimate.unwrap_or(0) as usize,
        preview: message.snippet.clone().filter(|_| !complete),
    })
}

/// Saves a message and makes its mailboxes exactly its labels'. Returns its
/// id when it's new to the store.
fn save(
    store: &Store,
    account: &AccountId,
    boxes: &HashMap<String, MailboxId>,
    message: &Message,
) -> Result<Option<MessageId>> {
    let mut incoming = incoming(message, boxes)?;
    let existing = store.by_remote(account, &message.id)?;
    if incoming.mailboxes.is_empty() {
        if let Some(id) = existing {
            store.forget(id)?;
        }
        return Ok(None);
    }
    match existing {
        // Only labels, for a message the store doesn't have: nothing to show.
        None if incoming.raw.is_empty() => Ok(None),
        None => store.upsert(account, &incoming).map(Some),
        Some(id) => {
            // Gmail has no answered or forwarded; keep what the store knows.
            let old = store.flags(id)?;
            incoming.flags.answered = old.answered;
            incoming.flags.forwarded = old.forwarded;
            store.upsert(account, &incoming)?;
            for (mailbox, _) in store.memberships(id)? {
                if !incoming.mailboxes.iter().any(|(m, _)| *m == mailbox) {
                    store.remove_from(id, mailbox)?;
                }
            }
            Ok(None)
        }
    }
}

/// What a run of history records changed, each id once.
#[derive(Debug, Default, PartialEq)]
struct Changes {
    added: Vec<String>,
    deleted: Vec<String>,
    /// Messages whose labels changed.
    touched: Vec<String>,
}

fn changes(records: &[History]) -> Changes {
    let mut out = Changes::default();
    let push = |list: &mut Vec<String>, id: &str| {
        if !list.iter().any(|i| i == id) {
            list.push(id.to_string());
        }
    };
    for record in records {
        for m in &record.messages_added {
            push(&mut out.added, &m.message.id);
        }
        for m in &record.messages_deleted {
            push(&mut out.deleted, &m.message.id);
        }
        for m in record.labels_added.iter().chain(&record.labels_removed) {
            push(&mut out.touched, &m.message.id);
        }
    }
    let deleted: HashSet<String> = out.deleted.iter().cloned().collect();
    out.added.retain(|id| !deleted.contains(id));
    let added: HashSet<String> = out.added.iter().cloned().collect();
    out.touched
        .retain(|id| !deleted.contains(id) && !added.contains(id));
    out
}

/// The labels to add and remove for a flag change.
fn flag_labels(
    seen: Option<bool>,
    flagged: Option<bool>,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut add = Vec::new();
    let mut remove = Vec::new();
    match seen {
        Some(true) => remove.push("UNREAD"),
        Some(false) => add.push("UNREAD"),
        None => {}
    }
    match flagged {
        Some(true) => add.push("STARRED"),
        Some(false) => remove.push("STARRED"),
        None => {}
    }
    (add, remove)
}

/// A label's new full name: `name` replaces the last part of `path`,
/// unless it's a whole path itself.
fn renamed_path(path: &str, name: &str) -> String {
    let name = name.trim_matches('/');
    match path.rsplit_once('/') {
        Some((parent, _)) if !name.contains('/') => format!("{parent}/{name}"),
        _ => name.to_string(),
    }
}

/// The message with a Bcc header for envelope recipients its headers
/// don't name, since Gmail sends to the headers' recipients.
fn with_bcc(raw: &[u8], envelope: &Envelope) -> Vec<u8> {
    let parsed = mime::parse(raw).unwrap_or_default();
    let named: HashSet<String> = parsed
        .to
        .iter()
        .chain(&parsed.cc)
        .chain(&parsed.bcc)
        .map(|a| a.email.to_lowercase())
        .collect();
    let mut missing: Vec<&str> = Vec::new();
    for email in &envelope.to {
        let email = email.trim();
        if !email.is_empty()
            && !named.contains(&email.to_lowercase())
            && !missing.iter().any(|m| m.eq_ignore_ascii_case(email))
        {
            missing.push(email);
        }
    }
    if missing.is_empty() {
        return raw.to_vec();
    }
    let mut out = format!("Bcc: {}\r\n", missing.join(", ")).into_bytes();
    out.extend_from_slice(raw);
    out
}

/// A multipart/mixed batch of GETs, each tagged with its index.
fn batch_body(boundary: &str, paths: &[String]) -> String {
    let mut out = String::new();
    for (i, path) in paths.iter().enumerate() {
        out.push_str(&format!(
            "--{boundary}\r\nContent-Type: application/http\r\nContent-ID: <item{i}>\r\n\r\nGET {path}\r\n\r\n"
        ));
    }
    out.push_str(&format!("--{boundary}--\r\n"));
    out
}

/// One answer in a batch reply.
#[derive(Debug, PartialEq)]
struct Part {
    index: Option<usize>,
    status: u16,
    body: Vec<u8>,
}

/// Splits text at its first blank line.
fn split_head(text: &str) -> (&str, &str) {
    let crlf = text.find("\r\n\r\n").map(|i| (i, 4));
    let lf = text.find("\n\n").map(|i| (i, 2));
    match (crlf, lf) {
        (Some(a), Some(b)) => {
            let (i, n) = if a.0 <= b.0 { a } else { b };
            (&text[..i], &text[i + n..])
        }
        (Some((i, n)), None) | (None, Some((i, n))) => (&text[..i], &text[i + n..]),
        (None, None) => (text, ""),
    }
}

/// The answers in a batch reply, given its Content-Type.
fn parse_batch(content_type: &str, body: &[u8]) -> Vec<Part> {
    let Some(boundary) = content_type.split(';').find_map(|p| {
        let p = p.trim();
        p.get(..9)
            .filter(|k| k.eq_ignore_ascii_case("boundary="))
            .map(|_| p[9..].trim_matches('"').to_string())
    }) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(body);
    let delimiter = format!("--{boundary}");
    let mut parts = Vec::new();
    for segment in text.split(delimiter.as_str()).skip(1) {
        if segment.starts_with("--") {
            break;
        }
        let segment = segment.trim_start_matches(['\r', '\n']);
        let (outer, inner) = split_head(segment);
        let index = outer.lines().find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if !name.trim().eq_ignore_ascii_case("content-id") {
                return None;
            }
            let digits: String = value
                .rsplit("item")
                .next()?
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            digits.parse().ok()
        });
        let inner = inner.trim_start_matches(['\r', '\n']);
        let (head, payload) = split_head(inner);
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        parts.push(Part {
            index,
            status,
            body: payload.trim_end().as_bytes().to_vec(),
        });
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> Vec<Label> {
        serde_json::from_value::<LabelList>(json!({ "labels": [
            { "id": "INBOX", "name": "INBOX", "type": "system" },
            { "id": "SENT", "name": "SENT", "type": "system" },
            { "id": "DRAFT", "name": "DRAFT", "type": "system" },
            { "id": "SPAM", "name": "SPAM", "type": "system" },
            { "id": "TRASH", "name": "TRASH", "type": "system" },
            { "id": "IMPORTANT", "name": "IMPORTANT", "type": "system" },
            { "id": "STARRED", "name": "STARRED", "type": "system" },
            { "id": "UNREAD", "name": "UNREAD", "type": "system" },
            { "id": "CHAT", "name": "CHAT", "type": "system" },
            { "id": "CATEGORY_SOCIAL", "name": "CATEGORY_SOCIAL", "type": "system" },
            { "id": "Label_1", "name": "Work", "type": "user" },
            { "id": "Label_2", "name": "Work/Clients", "type": "user",
              "color": { "textColor": "#ffffff", "backgroundColor": "#4a86e8" } }
        ]}))
        .unwrap()
        .labels
    }

    fn boxes() -> HashMap<String, MailboxId> {
        [
            ("INBOX", 1),
            ("SENT", 2),
            ("SPAM", 3),
            ("TRASH", 4),
            ("Label_1", 5),
            ("ALL", 6),
            ("DRAFT", 7),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect()
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn labels_become_mailboxes() {
        let boxes = remote_mailboxes(&labels());
        let remotes: Vec<&str> = boxes.iter().map(|b| b.remote.as_str()).collect();
        assert_eq!(
            remotes,
            [
                "INBOX",
                "SENT",
                "DRAFT",
                "SPAM",
                "TRASH",
                "IMPORTANT",
                "Label_1",
                "Label_2",
                "ALL"
            ]
        );
        let role = |remote: &str| boxes.iter().find(|b| b.remote == remote).unwrap();
        assert_eq!(role("INBOX").role, Role::Inbox);
        assert_eq!(role("DRAFT").role, Role::Drafts);
        assert_eq!(role("SPAM").role, Role::Junk);
        assert_eq!(role("TRASH").role, Role::Trash);
        assert_eq!(role("IMPORTANT").role, Role::Important);
        assert!(!role("INBOX").is_label);
        let all = role("ALL");
        assert_eq!(
            (all.role, all.name.as_str(), all.is_label),
            (Role::All, "All Mail", false)
        );
        let clients = role("Label_2");
        assert_eq!(clients.path, "Work/Clients");
        assert_eq!(clients.name, "Clients");
        assert_eq!(clients.role, Role::Custom);
        assert!(clients.is_label);
        assert_eq!(clients.color.as_deref(), Some("#4a86e8"));
        assert_eq!(role("Label_1").color, None);
    }

    #[test]
    fn labels_give_flags_and_mailboxes() {
        let (flags, mailboxes) = placement(
            &ids(&["INBOX", "UNREAD", "STARRED", "Label_1", "CATEGORY_UPDATES"]),
            &boxes(),
        );
        assert!(!flags.seen && flags.flagged && !flags.draft);
        assert_eq!(mailboxes, [1, 5, 6]);

        // Archived: in no label but still in All Mail.
        let (flags, mailboxes) = placement(&ids(&["IMPORTANT"]), &boxes());
        assert!(flags.seen && !flags.flagged);
        assert_eq!(mailboxes, [6]);

        let (_, mailboxes) = placement(&ids(&["SPAM", "UNREAD"]), &boxes());
        assert_eq!(mailboxes, [3]);
        let (_, mailboxes) = placement(&ids(&["TRASH", "Label_1"]), &boxes());
        assert_eq!(mailboxes, [4, 5]);
        let (flags, _) = placement(&ids(&["DRAFT"]), &boxes());
        assert!(flags.draft);
    }

    #[test]
    fn metadata_becomes_a_header_only_message() {
        let message: Message = serde_json::from_value(json!({
            "id": "18c1", "threadId": "18c0", "labelIds": ["INBOX", "UNREAD"],
            "snippet": "Are you free at noon?", "internalDate": "1764583200000", "sizeEstimate": 4321,
            "payload": { "headers": [
                { "name": "From", "value": "Ann Lee <ann@example.com>" },
                { "name": "To", "value": "me@example.org" },
                { "name": "Subject", "value": "Lunch?" },
                { "name": "Date", "value": "Mon, 1 Dec 2025 10:00:00 +0000" },
                { "name": "Message-ID", "value": "<a1@example.com>" },
                { "name": "In-Reply-To", "value": "<a0@example.com>" },
                { "name": "References", "value": "<z@example.com>\r\n <a0@example.com>" }
            ]}
        }))
        .unwrap();
        let incoming = incoming(&message, &boxes()).unwrap();
        assert!(!incoming.complete);
        assert!(incoming.raw.ends_with(b"\r\n\r\n"));
        assert_eq!(incoming.thread.as_deref(), Some("18c0"));
        assert_eq!(incoming.received, Some(1_764_583_200));
        assert_eq!(incoming.size, 4321);
        assert_eq!(incoming.preview.as_deref(), Some("Are you free at noon?"));
        assert_eq!(incoming.mailboxes, [(1, None), (6, None)]);
        let parsed = mime::parse(&incoming.raw).unwrap();
        assert_eq!(parsed.subject, "Lunch?");
        assert_eq!(parsed.from.email, "ann@example.com");
        assert_eq!(parsed.from.name.as_deref(), Some("Ann Lee"));
        assert!(
            parsed
                .message_id
                .as_deref()
                .unwrap()
                .contains("a1@example.com")
        );
        assert!(
            parsed
                .in_reply_to
                .as_deref()
                .unwrap()
                .contains("a0@example.com")
        );
        assert_eq!(parsed.references.len(), 2);
    }

    #[test]
    fn raw_messages_decode_from_base64url() {
        let original = b"Subject: Hi?\r\nFrom: a@b.c\r\n\r\n\xff\xfe>>>???\r\n".to_vec();
        let padded = base64::engine::general_purpose::URL_SAFE.encode(&original);
        let unpadded = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&original);
        assert!(padded.contains(['-', '_']) || unpadded.contains(['-', '_']));
        assert_eq!(decode(&padded).unwrap(), original);
        assert_eq!(decode(&unpadded).unwrap(), original);
        assert_eq!(decode(&B64.encode(&original)).unwrap(), original);
        assert!(decode("not base64!").is_err());

        let message = Message {
            id: "1".into(),
            raw: Some(unpadded),
            label_ids: ids(&["SENT"]),
            ..Message::default()
        };
        let incoming = incoming(&message, &boxes()).unwrap();
        assert!(incoming.complete);
        assert_eq!(incoming.raw, original);
        assert_eq!(incoming.preview, None);
        assert!(!is_arrival(&message.label_ids));
    }

    #[test]
    fn history_becomes_adds_deletes_and_label_changes() {
        let reply: HistoryResponse = serde_json::from_value(json!({
            "historyId": "999",
            "nextPageToken": "next",
            "history": [
                { "id": "1", "messagesAdded": [ { "message": { "id": "a", "threadId": "t", "labelIds": ["INBOX"] } } ] },
                { "id": "2", "labelsAdded": [ { "message": { "id": "b" }, "labelIds": ["STARRED"] } ] },
                { "id": "3", "labelsRemoved": [ { "message": { "id": "a" }, "labelIds": ["UNREAD"] } ] },
                { "id": "4", "messagesAdded": [ { "message": { "id": "c" } } ],
                  "messagesDeleted": [ { "message": { "id": "d" } } ] },
                { "id": "5", "messagesDeleted": [ { "message": { "id": "c" } } ],
                  "labelsRemoved": [ { "message": { "id": "b" }, "labelIds": ["INBOX"] } ] }
            ]
        }))
        .unwrap();
        assert_eq!(reply.history_id.as_deref(), Some("999"));
        assert_eq!(reply.next_page_token.as_deref(), Some("next"));
        assert_eq!(
            changes(&reply.history),
            Changes {
                added: ids(&["a"]),
                deleted: ids(&["d", "c"]),
                touched: ids(&["b"])
            }
        );
    }

    #[test]
    fn batch_replies_split_into_parts() {
        let body = batch_body(
            "xyz",
            &ids(&["/gmail/v1/users/me/messages/a?format=minimal"]),
        );
        assert!(body.contains(
            "Content-ID: <item0>\r\n\r\nGET /gmail/v1/users/me/messages/a?format=minimal\r\n"
        ));
        assert!(body.ends_with("--xyz--\r\n"));

        let reply = "--batch_abc\r\n\
Content-Type: application/http\r\n\
Content-ID: <response-item1>\r\n\
\r\n\
HTTP/1.1 200 OK\r\n\
Content-Type: application/json; charset=UTF-8\r\n\
\r\n\
{\"id\": \"b\", \"labelIds\": [\"INBOX\"]}\r\n\
--batch_abc\r\n\
Content-Type: application/http\r\n\
Content-ID: <response-item0>\r\n\
\r\n\
HTTP/1.1 404 Not Found\r\n\
\r\n\
{\"error\": {\"code\": 404, \"message\": \"Not Found\"}}\r\n\
--batch_abc--\r\n";
        let parts = parse_batch("multipart/mixed; boundary=batch_abc", reply.as_bytes());
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].index, parts[0].status), (Some(1), 200));
        let message: Message = serde_json::from_slice(&parts[0].body).unwrap();
        assert_eq!(message.id, "b");
        assert_eq!((parts[1].index, parts[1].status), (Some(0), 404));
        assert_eq!(api_error(404, &parts[1].body).code, ErrorCode::NotFound);
    }

    #[test]
    fn errors_map_to_codes() {
        let body = br#"{"error": {"code": 403, "message": "Rate", "errors": [{"reason": "userRateLimitExceeded"}]}}"#;
        assert_eq!(api_error(403, body).code, ErrorCode::Server);
        let error = api_error(
            401,
            br#"{"error": {"code": 401, "message": "Invalid Credentials"}}"#,
        );
        assert_eq!(error.code, ErrorCode::Auth);
        assert!(error.message.contains("Invalid Credentials"));
        assert_eq!(api_error(403, b"{}").code, ErrorCode::Auth);
        assert_eq!(api_error(429, b"").code, ErrorCode::Server);
        assert_eq!(api_error(503, b"oops").code, ErrorCode::Server);
    }

    #[test]
    fn flag_changes_become_label_changes() {
        assert_eq!(
            flag_labels(Some(false), Some(true)),
            (vec!["UNREAD", "STARRED"], vec![])
        );
        assert_eq!(
            flag_labels(Some(true), Some(false)),
            (vec![], vec!["UNREAD", "STARRED"])
        );
        assert_eq!(flag_labels(None, None), (vec![], vec![]));
    }

    #[test]
    fn renames_keep_the_parent() {
        assert_eq!(renamed_path("Work/Clients", "Customers"), "Work/Customers");
        assert_eq!(renamed_path("Work", "Job"), "Job");
        assert_eq!(renamed_path("Work/Clients", "Home/Clients"), "Home/Clients");
    }

    #[test]
    fn hidden_recipients_go_in_bcc() {
        let raw =
            b"From: me@example.org\r\nTo: Ann <ann@example.com>\r\nSubject: Hi\r\n\r\nHello\r\n";
        let envelope = Envelope {
            from: "me@example.org".into(),
            to: ids(&["ANN@example.com"]),
        };
        assert_eq!(with_bcc(raw, &envelope), raw.to_vec());
        let envelope = Envelope {
            from: "me@example.org".into(),
            to: ids(&["ann@example.com", "bo@example.net"]),
        };
        let sent = with_bcc(raw, &envelope);
        assert!(sent.starts_with(b"Bcc: bo@example.net\r\nFrom:"));
        let parsed = mime::parse(&sent).unwrap();
        assert_eq!(parsed.bcc[0].email, "bo@example.net");
    }

    #[test]
    fn saving_reconciles_memberships_and_keeps_answered() {
        let store = Store::memory().unwrap();
        let account = AccountId("g".into());
        let mailboxes = store
            .set_mailboxes(&account, &remote_mailboxes(&labels()))
            .unwrap();
        let boxes: HashMap<String, MailboxId> =
            mailboxes.into_iter().map(|m| (m.remote, m.id)).collect();
        let raw = B64.encode(b"Subject: Hi\r\nFrom: a@b.c\r\nMessage-ID: <x@y>\r\n\r\nbody\r\n");
        let message = Message {
            id: "m1".into(),
            thread_id: Some("t1".into()),
            label_ids: ids(&["INBOX", "UNREAD", "Label_1"]),
            raw: Some(raw),
            ..Message::default()
        };
        let id = save(&store, &account, &boxes, &message).unwrap().unwrap();
        let mut held: Vec<MailboxId> = store
            .memberships(id)
            .unwrap()
            .into_iter()
            .map(|m| m.0)
            .collect();
        held.sort();
        let mut want = vec![boxes["INBOX"], boxes["Label_1"], boxes["ALL"]];
        want.sort();
        assert_eq!(held, want);
        store
            .change_flags(
                id,
                crate::store::FlagChange {
                    answered: Some(true),
                    ..Default::default()
                },
            )
            .unwrap();

        // Archived and read: out of the Inbox and the label, still in All Mail.
        let minimal = Message {
            id: "m1".into(),
            label_ids: ids(&["CATEGORY_UPDATES"]),
            ..Message::default()
        };
        assert_eq!(save(&store, &account, &boxes, &minimal).unwrap(), None);
        assert_eq!(store.memberships(id).unwrap(), [(boxes["ALL"], None)]);
        let flags = store.flags(id).unwrap();
        assert!(flags.seen && flags.answered);

        // Trashed, then with no mailbox at all: gone.
        let trashed = Message {
            id: "m1".into(),
            label_ids: ids(&["TRASH"]),
            ..Message::default()
        };
        save(&store, &account, &boxes, &trashed).unwrap();
        assert_eq!(store.memberships(id).unwrap(), [(boxes["TRASH"], None)]);
        let nowhere = Message {
            id: "m1".into(),
            label_ids: ids(&["SPAM", "CHAT"]),
            ..Message::default()
        };
        let mut no_spam = boxes.clone();
        no_spam.remove("SPAM");
        save(&store, &account, &no_spam, &nowhere).unwrap();
        assert_eq!(store.by_remote(&account, "m1").unwrap(), None);
    }
}
