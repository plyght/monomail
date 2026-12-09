//! JMAP (RFC 8620 and RFC 8621), as Fastmail and Stalwart serve it. A message
//! can be in several mailboxes, and the server's state strings say what
//! changed since the last sync.

use super::{
    BODIES_UP_FRONT, Backend, Credential, FIRST_SYNC, Filed, Report, http, network, server,
};
use crate::accounts::Account;
use crate::model::{AccountId, Flags, MailboxId, MessageId, Role};
use crate::store::{Envelope, FlagChange, Incoming, Op, RemoteMailbox, Store};
use crate::{Error, ErrorCode, Result};
use base64::Engine;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::io::BufRead;
use std::time::{Duration, Instant};

const CORE: &str = "urn:ietf:params:jmap:core";
const MAIL: &str = "urn:ietf:params:jmap:mail";
const SUBMISSION: &str = "urn:ietf:params:jmap:submission";

/// The headers a message's row needs before its body arrives.
const HEADERS: &[&str] = &[
    "From",
    "Sender",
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
];

/// The largest message body read into memory.
const MAX_BLOB: u64 = 200 * 1024 * 1024;

pub struct Jmap {
    agent: ureq::Agent,
    account: AccountId,
    email: String,
    authorization: String,
    session: Session,
    identities: Option<Vec<Identity>>,
    /// The states the store was last brought up to, for `wait`.
    known: SyncState,
}

/// What the session resource says, for this account.
#[derive(Clone, Debug, PartialEq)]
struct Session {
    account_id: String,
    submission_account_id: String,
    api_url: String,
    download_url: String,
    upload_url: String,
    event_source_url: Option<String>,
    using: Vec<String>,
    max_get: usize,
    max_calls: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSession {
    capabilities: HashMap<String, Value>,
    primary_accounts: HashMap<String, String>,
    api_url: String,
    download_url: String,
    upload_url: String,
    #[serde(default)]
    event_source_url: Option<String>,
}

/// Reads the session resource fetched from `base`.
fn parse_session(body: &[u8], base: &str) -> Result<Session> {
    let raw: RawSession = serde_json::from_slice(body)
        .map_err(|e| server(format!("The server's JMAP session didn't make sense: {e}.")))?;
    let account_id = raw.primary_accounts.get(MAIL).cloned().ok_or_else(|| {
        Error::new(
            ErrorCode::Unsupported,
            "This JMAP server has no mail account.",
        )
    })?;
    let submission_account_id = raw
        .primary_accounts
        .get(SUBMISSION)
        .cloned()
        .unwrap_or_else(|| account_id.clone());
    let core = raw.capabilities.get(CORE);
    let limit = |name: &str, fallback: usize| {
        core.and_then(|c| c.get(name))
            .and_then(Value::as_u64)
            .map_or(fallback, |n| (n as usize).max(1))
    };
    let mut using = vec![CORE.to_string(), MAIL.to_string()];
    if raw.capabilities.contains_key(SUBMISSION) {
        using.push(SUBMISSION.to_string());
    }
    let absolute = |url: &str| -> String {
        // A template's braces survive the join.
        url::Url::parse(base).and_then(|b| b.join(url)).map_or_else(
            |_| url.to_string(),
            |u| u.to_string().replace("%7B", "{").replace("%7D", "}"),
        )
    };
    Ok(Session {
        account_id,
        submission_account_id,
        api_url: absolute(&raw.api_url),
        download_url: absolute(&raw.download_url),
        upload_url: absolute(&raw.upload_url),
        event_source_url: raw
            .event_source_url
            .filter(|u| !u.is_empty())
            .map(|u| absolute(&u)),
        using,
        max_get: limit("maxObjectsInGet", 500).min(500),
        max_calls: limit("maxCallsInRequest", 16).min(16),
    })
}

/// Fills in a URL template's `{name}` variables, percent-encoded.
fn expand(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (name, value) in vars {
        let encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes())
            .collect::<String>()
            .replace('+', "%20");
        out = out.replace(&format!("{{{name}}}"), &encoded);
    }
    out
}

/// The JMAP states the store reflects, kept between syncs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct SyncState {
    mailbox: Option<String>,
    email: Option<String>,
}

impl SyncState {
    const PREFIX: &str = "jmap:";

    fn parse(saved: &str) -> SyncState {
        saved
            .strip_prefix(SyncState::PREFIX)
            .and_then(|json| serde_json::from_str(json).ok())
            .unwrap_or_default()
    }

    fn encode(&self) -> String {
        format!(
            "{}{}",
            SyncState::PREFIX,
            serde_json::to_string(self).unwrap_or_default()
        )
    }
}

// Shapes of the objects Monomail reads.

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JMailbox {
    id: String,
    name: String,
    #[serde(default)]
    parent_id: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetResponse<T> {
    state: String,
    list: Vec<T>,
    #[serde(default)]
    not_found: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct QueryResponse {
    ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangesResponse {
    new_state: String,
    has_more_changes: bool,
    created: Vec<String>,
    updated: Vec<String>,
    destroyed: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JEmail {
    id: String,
    #[serde(default)]
    blob_id: Option<String>,
    #[serde(default)]
    thread_id: Option<String>,
    #[serde(default)]
    mailbox_ids: Option<HashMap<String, bool>>,
    #[serde(default)]
    keywords: Option<HashMap<String, bool>>,
    #[serde(default)]
    size: Option<usize>,
    #[serde(default)]
    received_at: Option<String>,
    #[serde(default)]
    preview: Option<String>,
    /// The `header:Name:asRaw` properties.
    #[serde(flatten)]
    rest: HashMap<String, Value>,
}

#[derive(Debug, Deserialize)]
struct SetError {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    description: Option<String>,
}

impl SetError {
    fn sentence(&self) -> String {
        self.description
            .clone()
            .unwrap_or_else(|| self.kind.clone())
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetResponse {
    #[serde(default)]
    created: Option<HashMap<String, Value>>,
    #[serde(default)]
    not_created: Option<HashMap<String, SetError>>,
    #[serde(default)]
    not_updated: Option<HashMap<String, SetError>>,
    #[serde(default)]
    not_destroyed: Option<HashMap<String, SetError>>,
}

impl SetResponse {
    /// Fails with the server's reason when any part of the set failed;
    /// destroying what's already gone is fine.
    fn check(&self, what: &str) -> Result<()> {
        let failed = self
            .not_created
            .iter()
            .chain(&self.not_updated)
            .flat_map(|m| m.values())
            .chain(
                self.not_destroyed
                    .iter()
                    .flat_map(|m| m.values())
                    .filter(|e| e.kind != "notFound"),
            )
            .next();
        match failed {
            Some(e) => Err(server(format!(
                "The server wouldn't {what}: {}.",
                e.sentence().trim_end_matches('.')
            ))),
            None => Ok(()),
        }
    }

    /// The id the server gave the object created as `key`.
    fn created_id(&self, key: &str) -> Option<String> {
        self.created
            .as_ref()?
            .get(key)?
            .get("id")?
            .as_str()
            .map(String::from)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Upload {
    blob_id: String,
}

#[derive(Clone, Debug, Deserialize)]
struct Identity {
    id: String,
    email: String,
}

/// A request's method responses, by call id.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Responses {
    method_responses: Vec<(String, Value, String)>,
}

impl Responses {
    /// The method error a call failed with, by its type.
    fn error(&self, id: &str) -> Option<(&str, Option<&str>)> {
        self.method_responses
            .iter()
            .find(|(name, _, call)| name == "error" && call == id)
            .map(|(_, args, _)| {
                (
                    args.get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("serverFail"),
                    args.get("description").and_then(Value::as_str),
                )
            })
    }

    fn get<T: DeserializeOwned>(&self, id: &str, method: &str) -> Result<T> {
        if let Some((kind, description)) = self.error(id) {
            return Err(server(format!(
                "The server couldn't do {method}: {}.",
                description.unwrap_or(kind).trim_end_matches('.')
            )));
        }
        let args = self
            .method_responses
            .iter()
            .find(|(name, _, call)| name == method && call == id)
            .map(|(_, args, _)| args)
            .ok_or_else(|| server(format!("The server didn't answer {method}.")))?;
        T::deserialize(args).map_err(|e| {
            server(format!(
                "The server's answer to {method} didn't make sense: {e}."
            ))
        })
    }
}

/// Mailboxes as the store lists them, with paths from their parents.
fn remote_mailboxes(list: &[JMailbox]) -> Vec<RemoteMailbox> {
    let by_id: HashMap<&str, &JMailbox> = list.iter().map(|m| (m.id.as_str(), m)).collect();
    list.iter()
        .map(|m| {
            let mut parts = vec![m.name.as_str()];
            let mut seen = HashSet::from([m.id.as_str()]);
            let mut parent = m.parent_id.as_deref();
            while let Some(p) = parent.and_then(|id| by_id.get(id)) {
                if !seen.insert(p.id.as_str()) {
                    break;
                }
                parts.push(p.name.as_str());
                parent = p.parent_id.as_deref();
            }
            parts.reverse();
            RemoteMailbox {
                remote: m.id.clone(),
                name: m.name.clone(),
                path: parts.join("/"),
                role: role(m.role.as_deref()),
                is_label: false,
                color: None,
            }
        })
        .collect()
}

fn role(jmap: Option<&str>) -> Role {
    match jmap.map(str::to_ascii_lowercase).as_deref() {
        Some("inbox") => Role::Inbox,
        Some("drafts") => Role::Drafts,
        Some("sent") => Role::Sent,
        Some("archive") => Role::Archive,
        Some("junk") => Role::Junk,
        Some("trash") => Role::Trash,
        Some("all") => Role::All,
        _ => Role::Custom,
    }
}

fn flags(keywords: &HashMap<String, bool>) -> Flags {
    let has = |k: &str| {
        keywords
            .iter()
            .any(|(name, on)| *on && name.eq_ignore_ascii_case(k))
    };
    Flags {
        seen: has("$seen"),
        flagged: has("$flagged"),
        answered: has("$answered"),
        forwarded: has("$forwarded"),
        draft: has("$draft"),
    }
}

/// A message with only the headers the server listed, for its row until
/// the body arrives.
fn header_only(email: &JEmail) -> Vec<u8> {
    let mut out = String::new();
    for name in HEADERS {
        let Some(value) = email
            .rest
            .get(&header_property(name))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let value = value.trim_end_matches(['\r', '\n']);
        if value.trim().is_empty() {
            continue;
        }
        out.push_str(name);
        out.push(':');
        if !value.starts_with([' ', '\t']) {
            out.push(' ');
        }
        out.push_str(value);
        out.push_str("\r\n");
    }
    out.push_str("\r\n");
    out.into_bytes()
}

fn header_property(name: &str) -> String {
    format!("header:{name}:asRaw")
}

fn email_properties() -> Vec<String> {
    [
        "id",
        "blobId",
        "threadId",
        "mailboxIds",
        "keywords",
        "size",
        "receivedAt",
        "preview",
    ]
    .into_iter()
    .map(String::from)
    .chain(HEADERS.iter().map(|h| header_property(h)))
    .collect()
}

/// What the store keeps of an email: its body if `raw` is given, else its
/// headers.
fn incoming(email: &JEmail, boxes: &HashMap<String, MailboxId>, raw: Option<Vec<u8>>) -> Incoming {
    let mut mailboxes: Vec<(MailboxId, Option<u32>)> = email
        .mailbox_ids
        .iter()
        .flatten()
        .filter(|(_, on)| **on)
        .filter_map(|(remote, _)| boxes.get(remote).map(|&id| (id, None)))
        .collect();
    mailboxes.sort_unstable();
    let complete = raw.is_some();
    Incoming {
        remote: email.id.clone(),
        raw: raw.unwrap_or_else(|| header_only(email)),
        complete,
        flags: email.keywords.as_ref().map(flags).unwrap_or_default(),
        mailboxes,
        thread: email.thread_id.clone(),
        received: email
            .received_at
            .as_deref()
            .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
            .map(|t| t.timestamp()),
        size: email.size.unwrap_or(0),
        preview: email.preview.clone(),
    }
}

/// Stores a message and takes it out of the mailboxes it left. One in no
/// mailbox the store knows is forgotten.
fn record(store: &Store, account: &AccountId, incoming: &Incoming) -> Result<Option<MessageId>> {
    if incoming.mailboxes.is_empty() {
        if let Some(id) = store.by_remote(account, &incoming.remote)? {
            store.forget(id)?;
        }
        return Ok(None);
    }
    let id = store.upsert(account, incoming)?;
    for (mailbox, _) in store.memberships(id)? {
        if !incoming.mailboxes.iter().any(|(m, _)| *m == mailbox) {
            store.remove_from(id, mailbox)?;
        }
    }
    Ok(Some(id))
}

/// Whether a push `StateChange` says the account's mail moved on from `known`.
fn changed_since(data: &str, account_id: &str, known: &SyncState) -> bool {
    let Ok(change) = serde_json::from_str::<Value>(data) else {
        return false;
    };
    let Some(states) = change.get("changed").and_then(|c| c.get(account_id)) else {
        return false;
    };
    let differs = |kind: &str, known: &Option<String>| {
        states
            .get(kind)
            .and_then(Value::as_str)
            .is_some_and(|state| known.as_deref() != Some(state))
    };
    differs("Email", &known.email) || differs("Mailbox", &known.mailbox)
}

/// A keyword patch for a flag change, as `keywords/$seen: true` or null.
fn keyword_patch(change: &FlagChange) -> Map<String, Value> {
    [
        ("$seen", change.seen),
        ("$flagged", change.flagged),
        ("$answered", change.answered),
        ("$forwarded", change.forwarded),
    ]
    .into_iter()
    .filter_map(|(k, v)| {
        v.map(|on| {
            (
                format!("keywords/{k}"),
                if on { Value::Bool(true) } else { Value::Null },
            )
        })
    })
    .collect()
}

impl Jmap {
    pub fn connect(account: &Account, session_url: &str, credential: Credential) -> Result<Jmap> {
        let authorization = match credential {
            Credential::Password(password) => format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD
                    .encode(format!("{}:{password}", account.email))
            ),
            Credential::Bearer(token) => format!("Bearer {token}"),
        };
        let agent = http();
        let mut response = agent
            .get(session_url)
            .header("Authorization", &authorization)
            .header("Accept", "application/json")
            .call()
            .map_err(network)?;
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_vec().map_err(network)?;
        if status == 401 || status == 403 {
            return Err(Error::new(
                ErrorCode::Auth,
                format!(
                    "The server didn't accept the password for {}.",
                    account.email
                ),
            ));
        }
        if !(200..300).contains(&status) {
            return Err(server(format!(
                "The JMAP server answered {status} for its session."
            )));
        }
        Ok(Jmap {
            agent,
            account: account.id.clone(),
            email: account.email.clone(),
            authorization,
            session: parse_session(&body, session_url)?,
            identities: None,
            known: SyncState::default(),
        })
    }

    /// Fails with a sentence for an HTTP status that isn't success.
    fn check_status(&self, status: u16, body: &[u8]) -> Result<()> {
        if (200..300).contains(&status) {
            return Ok(());
        }
        if status == 401 || status == 403 {
            return Err(Error::new(
                ErrorCode::Auth,
                format!("Sign in to {} again.", self.email),
            ));
        }
        let detail = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| v.get("detail").and_then(Value::as_str).map(String::from))
            .unwrap_or_else(|| format!("HTTP {status}"));
        Err(server(format!(
            "The JMAP server refused the request: {}.",
            detail.trim_end_matches('.')
        )))
    }

    /// Makes one API request of several method calls, each `(id, method, args)`.
    fn call(&self, calls: Vec<(String, &str, Value)>) -> Result<Responses> {
        let method_calls: Vec<Value> = calls
            .into_iter()
            .map(|(id, method, mut args)| {
                if let Some(obj) = args.as_object_mut() {
                    let account = if method.starts_with("EmailSubmission")
                        || method.starts_with("Identity")
                    {
                        &self.session.submission_account_id
                    } else {
                        &self.session.account_id
                    };
                    obj.entry("accountId")
                        .or_insert_with(|| account.clone().into());
                }
                json!([method, args, id])
            })
            .collect();
        let request = json!({ "using": self.session.using, "methodCalls": method_calls });
        let mut response = self
            .agent
            .post(&self.session.api_url)
            .header("Authorization", &self.authorization)
            .config()
            .timeout_global(Some(Duration::from_secs(120)))
            .build()
            .send_json(&request)
            .map_err(network)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BLOB)
            .read_to_vec()
            .map_err(network)?;
        self.check_status(status, &body)?;
        serde_json::from_slice(&body)
            .map_err(|e| server(format!("The JMAP server's answer didn't make sense: {e}.")))
    }

    fn call_one<T: DeserializeOwned>(&self, method: &str, args: Value) -> Result<T> {
        self.call(vec![("0".into(), method, args)])?
            .get("0", method)
    }

    fn download(&self, blob_id: &str) -> Result<Vec<u8>> {
        let url = expand(
            &self.session.download_url,
            &[
                ("accountId", &self.session.account_id),
                ("blobId", blob_id),
                ("type", "message/rfc822"),
                ("name", "message.eml"),
            ],
        );
        let mut response = self
            .agent
            .get(&url)
            .header("Authorization", &self.authorization)
            .config()
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .call()
            .map_err(network)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(MAX_BLOB)
            .read_to_vec()
            .map_err(network)?;
        self.check_status(status, &body)?;
        Ok(body)
    }

    fn upload(&self, raw: &[u8]) -> Result<String> {
        let url = expand(
            &self.session.upload_url,
            &[("accountId", &self.session.account_id)],
        );
        let mut response = self
            .agent
            .post(&url)
            .header("Authorization", &self.authorization)
            .header("Content-Type", "message/rfc822")
            .config()
            .timeout_global(Some(Duration::from_secs(300)))
            .build()
            .send(raw)
            .map_err(network)?;
        let status = response.status().as_u16();
        let body = response.body_mut().read_to_vec().map_err(network)?;
        self.check_status(status, &body)?;
        let upload: Upload = serde_json::from_slice(&body).map_err(|e| {
            server(format!(
                "The server's upload answer didn't make sense: {e}."
            ))
        })?;
        Ok(upload.blob_id)
    }

    /// Emails by id, a few requests' worth at a time. Ids the server doesn't
    /// have come back second.
    fn get_emails(&self, ids: &[String]) -> Result<(Vec<JEmail>, Vec<String>)> {
        let properties = email_properties();
        let (mut list, mut missing) = (Vec::new(), Vec::new());
        let chunks: Vec<&[String]> = ids.chunks(self.session.max_get).collect();
        for group in chunks.chunks(self.session.max_calls) {
            let calls = group
                .iter()
                .enumerate()
                .map(|(i, chunk)| {
                    (
                        i.to_string(),
                        "Email/get",
                        json!({ "ids": chunk, "properties": properties }),
                    )
                })
                .collect();
            let responses = self.call(calls)?;
            for i in 0..group.len() {
                let got: GetResponse<JEmail> = responses.get(&i.to_string(), "Email/get")?;
                list.extend(got.list);
                missing.extend(got.not_found.unwrap_or_default());
            }
        }
        Ok((list, missing))
    }

    /// The store's mailbox ids by JMAP mailbox id.
    fn boxes(&self, store: &Store) -> Result<HashMap<String, MailboxId>> {
        Ok(store
            .mailboxes(Some(&self.account))?
            .into_iter()
            .map(|m| (m.remote, m.id))
            .collect())
    }

    /// Bodies for the first `limit` of `emails` the store lacks. A body that
    /// fails to download arrives later, when opened.
    fn bodies(
        &self,
        store: &Store,
        emails: &[&JEmail],
        limit: usize,
    ) -> Result<HashMap<String, Vec<u8>>> {
        let mut out = HashMap::new();
        for email in emails.iter().take(limit) {
            let complete = match store.by_remote(&self.account, &email.id)? {
                Some(id) => store.raw(id)?.1,
                None => false,
            };
            if complete {
                continue;
            }
            if let Some(blob) = &email.blob_id
                && let Ok(raw) = self.download(blob)
            {
                out.insert(email.id.clone(), raw);
            }
        }
        Ok(out)
    }

    /// Writes emails and forgets destroyed ones in one transaction. Returns
    /// the ids of messages the store didn't have before.
    fn write(
        &self,
        store: &Store,
        emails: &[JEmail],
        mut bodies: HashMap<String, Vec<u8>>,
        destroyed: &[String],
    ) -> Result<Vec<MessageId>> {
        let boxes = self.boxes(store)?;
        store.batch(|store| {
            let mut new = Vec::new();
            for remote in destroyed {
                if let Some(id) = store.by_remote(&self.account, remote)? {
                    store.forget(id)?;
                }
            }
            for email in emails {
                let existed = store.by_remote(&self.account, &email.id)?.is_some();
                let incoming = incoming(email, &boxes, bodies.remove(&email.id));
                if let Some(id) = record(store, &self.account, &incoming)?
                    && !existed
                {
                    new.push(id);
                }
            }
            Ok(new)
        })
    }

    /// Reads the newest emails afresh, for a first sync or when the server
    /// can't say what changed. Returns the new Email state and new messages.
    fn full_sync(
        &self,
        store: &Store,
        first: bool,
        query: Option<(String, Vec<String>)>,
    ) -> Result<(String, Vec<MessageId>)> {
        let (state, ids) = match query {
            Some(found) => found,
            None => {
                let responses = self.call(vec![
                    ("s".into(), "Email/get", json!({ "ids": [] })),
                    ("q".into(), "Email/query", query_args()),
                ])?;
                let state: GetResponse<Value> = responses.get("s", "Email/get")?;
                let query: QueryResponse = responses.get("q", "Email/query")?;
                (state.state, query.ids)
            }
        };
        let (mut emails, mut gone) = self.get_emails(&ids)?;
        let window: HashSet<&String> = ids.iter().collect();
        if !first {
            // Messages the store has from before the window may be gone or changed.
            let mut older = HashSet::new();
            for mailbox in store.mailboxes(Some(&self.account))? {
                for (remote, _) in store.remotes_in(mailbox.id)? {
                    if !window.contains(&remote) {
                        older.insert(remote);
                    }
                }
            }
            let older: Vec<String> = older.into_iter().collect();
            let (found, missing) = self.get_emails(&older)?;
            emails.extend(found);
            gone.extend(missing);
        }
        let mut newest: Vec<&JEmail> = emails.iter().filter(|e| window.contains(&e.id)).collect();
        newest.sort_by(|a, b| b.received_at.cmp(&a.received_at));
        let bodies = self.bodies(store, &newest, BODIES_UP_FRONT)?;
        let new = self.write(store, &emails, bodies, &gone)?;
        Ok((state, if first { Vec::new() } else { new }))
    }

    /// Follows Email/changes from the first answer in `responses`. None when
    /// the server can't say what changed.
    fn changes(
        &self,
        store: &Store,
        responses: &Responses,
    ) -> Result<Option<(String, Vec<MessageId>)>> {
        let cannot = |r: &Responses| {
            r.error("c")
                .is_some_and(|(kind, _)| kind == "cannotCalculateChanges")
        };
        if cannot(responses) {
            return Ok(None);
        }
        let mut changes: ChangesResponse = responses.get("c", "Email/changes")?;
        let (mut created, mut updated, mut destroyed) = (Vec::new(), Vec::new(), Vec::new());
        loop {
            created.append(&mut changes.created);
            updated.append(&mut changes.updated);
            destroyed.append(&mut changes.destroyed);
            if !changes.has_more_changes {
                break;
            }
            let more = self.call(vec![(
                "c".into(),
                "Email/changes",
                changes_args(&changes.new_state),
            )])?;
            if cannot(&more) {
                return Ok(None);
            }
            changes = more.get("c", "Email/changes")?;
        }
        let gone: HashSet<&String> = destroyed.iter().collect();
        let mut ids: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for id in created.iter().chain(&updated) {
            if !gone.contains(id) && seen.insert(id) {
                ids.push(id.clone());
            }
        }
        let (emails, missing) = self.get_emails(&ids)?;
        destroyed.extend(missing);
        let created: HashSet<&String> = created.iter().collect();
        let mut fresh: Vec<&JEmail> = emails.iter().filter(|e| created.contains(&e.id)).collect();
        fresh.sort_by(|a, b| b.received_at.cmp(&a.received_at));
        let bodies = self.bodies(store, &fresh, BODIES_UP_FRONT)?;
        let new = self.write(store, &emails, bodies, &destroyed)?;
        Ok(Some((changes.new_state, new)))
    }

    /// Brings the store's mailboxes up to `list`.
    fn set_mailboxes(&self, store: &Store, list: &[JMailbox]) -> Result<()> {
        store.set_mailboxes(&self.account, &remote_mailboxes(list))?;
        Ok(())
    }

    /// Reads every mailbox again, after changing one.
    fn refresh_mailboxes(&self, store: &Store) -> Result<()> {
        let got: GetResponse<JMailbox> = self.call_one("Mailbox/get", mailbox_get_args())?;
        self.set_mailboxes(store, &got.list)
    }

    fn mailbox_remote(&self, store: &Store, mailbox: MailboxId) -> Result<String> {
        Ok(store.mailbox(mailbox)?.remote)
    }

    fn message_remote(&self, store: &Store, message: MessageId) -> Result<String> {
        Ok(store.remote(message)?.1)
    }

    /// Patches one email with `patch`.
    fn update_email(&self, remote: &str, patch: Map<String, Value>, what: &str) -> Result<()> {
        let set: SetResponse =
            self.call_one("Email/set", json!({ "update": { remote: patch } }))?;
        set.check(what)
    }

    /// The parent's id and the last part of a `/`-separated mailbox path.
    fn split_path<'a>(&self, store: &Store, path: &'a str) -> Result<(Option<String>, &'a str)> {
        match path.rsplit_once('/') {
            Some((parent, name)) => {
                let parent = store
                    .mailboxes(Some(&self.account))?
                    .into_iter()
                    .find(|m| m.path == parent)
                    .ok_or_else(|| Error::not_found(format!("There's no mailbox {parent}.")))?;
                Ok((Some(parent.remote), name))
            }
            None => Ok((None, path)),
        }
    }

    fn mailbox_set(&self, args: Value, what: &str) -> Result<SetResponse> {
        let set: SetResponse = self.call_one("Mailbox/set", args)?;
        set.check(what)?;
        Ok(set)
    }

    fn identity(&mut self, from: &str) -> Result<String> {
        if self.identities.is_none() {
            let got: GetResponse<Identity> =
                self.call_one("Identity/get", json!({ "ids": null }))?;
            self.identities = Some(got.list);
        }
        let identities = self.identities.as_deref().unwrap_or_default();
        identities
            .iter()
            .find(|i| i.email.eq_ignore_ascii_case(from))
            .or_else(|| identities.first())
            .map(|i| i.id.clone())
            .ok_or_else(|| server(format!("The server has no identity to send as {from}.")))
    }
}

fn mailbox_get_args() -> Value {
    json!({ "ids": null, "properties": ["id", "name", "parentId", "role"] })
}

fn changes_args(since: &str) -> Value {
    json!({ "sinceState": since, "maxChanges": 1000 })
}

fn query_args() -> Value {
    json!({
        "sort": [{ "property": "receivedAt", "isAscending": false }],
        "limit": FIRST_SYNC,
        "collapseThreads": false,
    })
}

impl Backend for Jmap {
    fn sync(&mut self, store: &Store, _progress: &mut dyn FnMut()) -> Result<Report> {
        let saved = store
            .sync_state(&self.account, None)?
            .map(|s| SyncState::parse(&s))
            .unwrap_or_default();
        let mut calls = vec![("m".to_string(), "Mailbox/get", mailbox_get_args())];
        match &saved.email {
            Some(since) => calls.push(("c".into(), "Email/changes", changes_args(since))),
            None => {
                calls.push(("s".into(), "Email/get", json!({ "ids": [] })));
                calls.push(("q".into(), "Email/query", query_args()));
            }
        }
        let responses = self.call(calls)?;
        let mailboxes: GetResponse<JMailbox> = responses.get("m", "Mailbox/get")?;
        if saved.mailbox.as_deref() != Some(mailboxes.state.as_str()) {
            self.set_mailboxes(store, &mailboxes.list)?;
        }

        let (email_state, new) = match &saved.email {
            None => {
                let state: GetResponse<Value> = responses.get("s", "Email/get")?;
                let query: QueryResponse = responses.get("q", "Email/query")?;
                self.full_sync(store, true, Some((state.state, query.ids)))?
            }
            Some(_) => match self.changes(store, &responses)? {
                Some(done) => done,
                None => self.full_sync(store, false, None)?,
            },
        };
        let state = SyncState {
            mailbox: Some(mailboxes.state),
            email: Some(email_state),
        };
        store.set_sync_state(&self.account, None, &state.encode())?;
        self.known = state;
        Ok(Report { new })
    }

    fn fetch(&mut self, store: &Store, message: MessageId) -> Result<()> {
        let remote = self.message_remote(store, message)?;
        let got: GetResponse<JEmail> = self.call_one(
            "Email/get",
            json!({ "ids": [remote], "properties": ["id", "blobId"] }),
        )?;
        let blob = got
            .list
            .first()
            .and_then(|e| e.blob_id.clone())
            .ok_or_else(|| Error::not_found("That message is no longer on the server."))?;
        let raw = self.download(&blob)?;
        store.set_raw(message, &raw)
    }

    fn apply(&mut self, store: &Store, op: &Op) -> Result<()> {
        match op {
            Op::Flags { message, set } => {
                let patch = keyword_patch(set);
                if patch.is_empty() {
                    return Ok(());
                }
                self.update_email(
                    &self.message_remote(store, *message)?,
                    patch,
                    "change the message's flags",
                )
            }
            Op::Move { message, from, to } => {
                let mut patch = Map::new();
                patch.insert(
                    format!("mailboxIds/{}", self.mailbox_remote(store, *from)?),
                    Value::Null,
                );
                patch.insert(
                    format!("mailboxIds/{}", self.mailbox_remote(store, *to)?),
                    Value::Bool(true),
                );
                self.update_email(
                    &self.message_remote(store, *message)?,
                    patch,
                    "move the message",
                )
            }
            Op::Label {
                message,
                mailbox,
                add,
            } => {
                let mut patch = Map::new();
                let value = if *add { Value::Bool(true) } else { Value::Null };
                patch.insert(
                    format!("mailboxIds/{}", self.mailbox_remote(store, *mailbox)?),
                    value,
                );
                let what = if *add {
                    "add the message to the mailbox"
                } else {
                    "take the message out of the mailbox"
                };
                self.update_email(&self.message_remote(store, *message)?, patch, what)
            }
            Op::Destroy { message } => {
                let remote = self.message_remote(store, *message)?;
                let set: SetResponse =
                    self.call_one("Email/set", json!({ "destroy": [remote] }))?;
                set.check("delete the message")
            }
            Op::Append { draft: Some(_), .. } => Ok(()),
            Op::Append {
                mailbox,
                raw_from_outbox,
                draft: None,
            } => {
                let Some(outgoing) = raw_from_outbox else {
                    return Ok(());
                };
                let raw = store.outgoing(*outgoing)?.raw;
                let target = store.mailbox(*mailbox)?;
                let mut keywords = json!({ "$seen": true });
                if target.role == Role::Drafts {
                    keywords["$draft"] = Value::Bool(true);
                }
                let blob = self.upload(&raw)?;
                let imported: SetResponse = self.call_one(
                    "Email/import",
                    json!({ "emails": { "a": {
                        "blobId": blob,
                        "mailboxIds": { target.remote: true },
                        "keywords": keywords,
                    } } }),
                )?;
                imported.check("save the message")?;
                if let Some(id) = imported.created_id("a") {
                    let created = imported.created.as_ref().and_then(|c| c.get("a"));
                    let incoming = Incoming {
                        remote: id,
                        flags: Flags {
                            seen: true,
                            draft: target.role == Role::Drafts,
                            ..Flags::default()
                        },
                        mailboxes: vec![(target.id, None)],
                        thread: created
                            .and_then(|c| c.get("threadId"))
                            .and_then(Value::as_str)
                            .map(String::from),
                        received: Some(crate::now()),
                        size: raw.len(),
                        complete: true,
                        raw,
                        preview: None,
                    };
                    store.upsert(&self.account, &incoming)?;
                }
                Ok(())
            }
            Op::CreateMailbox { name } => {
                let (parent, name) = self.split_path(store, name)?;
                self.mailbox_set(
                    json!({ "create": { "a": { "name": name, "parentId": parent } } }),
                    "create the mailbox",
                )?;
                self.refresh_mailboxes(store)
            }
            Op::RenameMailbox { mailbox, name } => {
                let remote = self.mailbox_remote(store, *mailbox)?;
                let mut patch = json!({ "name": name.rsplit('/').next().unwrap_or(name) });
                if name.contains('/') {
                    patch["parentId"] = self.split_path(store, name)?.0.into();
                }
                self.mailbox_set(json!({ "update": { remote: patch } }), "rename the mailbox")?;
                self.refresh_mailboxes(store)
            }
            Op::DeleteMailbox { mailbox } => {
                let remote = self.mailbox_remote(store, *mailbox)?;
                self.mailbox_set(
                    json!({ "destroy": [remote], "onDestroyRemoveEmails": true }),
                    "delete the mailbox",
                )?;
                self.refresh_mailboxes(store)
            }
        }
    }

    fn send(&mut self, store: &Store, raw: &[u8], envelope: &Envelope) -> Result<Filed> {
        if !self.session.using.iter().any(|u| u == SUBMISSION) {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "This JMAP server doesn't send mail.",
            ));
        }
        let identity = self.identity(&envelope.from)?;
        let drafts = store.mailbox_with_role(&self.account, Role::Drafts)?;
        let sent = store.mailbox_with_role(&self.account, Role::Sent)?;
        let mut done = Map::new();
        done.insert("keywords/$draft".into(), Value::Null);
        done.insert("keywords/$seen".into(), Value::Bool(true));
        let (into, keywords) = match (&drafts, &sent) {
            (Some(drafts), Some(sent)) => {
                done.insert(format!("mailboxIds/{}", drafts.remote), Value::Null);
                done.insert(format!("mailboxIds/{}", sent.remote), Value::Bool(true));
                (
                    drafts.remote.clone(),
                    json!({ "$draft": true, "$seen": true }),
                )
            }
            (Some(drafts), None) => (
                drafts.remote.clone(),
                json!({ "$draft": true, "$seen": true }),
            ),
            (None, Some(sent)) => (sent.remote.clone(), json!({ "$seen": true })),
            (None, None) => {
                return Err(server(
                    "This account has no Drafts or Sent mailbox to send from.",
                ));
            }
        };
        let blob = self.upload(raw)?;
        let rcpt: Vec<Value> = envelope
            .to
            .iter()
            .map(|to| json!({ "email": to }))
            .collect();
        let responses = self.call(vec![
            (
                "i".into(),
                "Email/import",
                json!({ "emails": { "msg": {
                    "blobId": blob,
                    "mailboxIds": { into: true },
                    "keywords": keywords,
                } } }),
            ),
            (
                "s".into(),
                "EmailSubmission/set",
                json!({
                    "create": { "sub": {
                        "identityId": identity,
                        "emailId": "#msg",
                        "envelope": { "mailFrom": { "email": envelope.from }, "rcptTo": rcpt },
                    } },
                    "onSuccessUpdateEmail": { "#sub": done },
                }),
            ),
        ])?;
        let imported: SetResponse = responses.get("i", "Email/import")?;
        imported.check("take the message to send")?;
        let submitted = responses
            .get::<SetResponse>("s", "EmailSubmission/set")
            .and_then(|s| s.check("send the message"));
        if let Err(e) = submitted {
            // Leave no stray draft behind a send that didn't happen.
            if let Some(id) = imported.created_id("msg") {
                let _ = self.call_one::<SetResponse>("Email/set", json!({ "destroy": [id] }));
            }
            return Err(e);
        }
        Ok(Filed::ByServer)
    }

    fn wait(&mut self, timeout: Duration) -> Result<bool> {
        let Some(template) = self.session.event_source_url.clone() else {
            wait_out(timeout);
            return Ok(false);
        };
        if timeout.is_zero() {
            return Ok(false);
        }
        let url = expand(
            &template,
            &[
                ("types", "Email,Mailbox"),
                ("closeafter", "no"),
                ("ping", "30"),
            ],
        );
        let deadline = Instant::now() + timeout;
        let response = self
            .agent
            .get(&url)
            .header("Authorization", &self.authorization)
            .header("Accept", "text/event-stream")
            .config()
            .timeout_global(Some(timeout))
            .timeout_per_read(Some(Duration::from_secs(90)))
            .build()
            .call();
        let mut response = match response {
            Ok(r) => r,
            Err(ureq::Error::Timeout(_)) => return Ok(false),
            Err(e) => return Err(network(e)),
        };
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().read_to_vec().unwrap_or_default();
            self.check_status(status, &body)?;
        }
        let mut reader = std::io::BufReader::new(response.body_mut().as_reader());
        let mut data = String::new();
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                // The server closed the stream: something may have changed.
                Ok(0) => return Ok(Instant::now() < deadline),
                Ok(_) => {}
                Err(_) if Instant::now() + Duration::from_secs(1) >= deadline => return Ok(false),
                Err(e) => return Err(network(e)),
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if changed_since(&data, &self.session.account_id, &self.known) {
                    return Ok(true);
                }
                data.clear();
            } else if let Some(more) = line.strip_prefix("data:") {
                if !data.is_empty() {
                    data.push('\n');
                }
                data.push_str(more.strip_prefix(' ').unwrap_or(more));
            }
        }
    }

    fn labels(&self) -> bool {
        true
    }
}

/// Waits out a poll's interval when the server can't push.
#[expect(
    clippy::disallowed_methods,
    reason = "A server without push has nothing to block on but time."
)]
fn wait_out(timeout: Duration) {
    std::thread::sleep(timeout);
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = r#"{
        "capabilities": {
            "urn:ietf:params:jmap:core": { "maxObjectsInGet": 4096, "maxCallsInRequest": 64, "maxSizeUpload": 50000000 },
            "urn:ietf:params:jmap:mail": {},
            "urn:ietf:params:jmap:submission": {}
        },
        "accounts": { "u1": { "name": "ann@example.com", "isPersonal": true } },
        "primaryAccounts": { "urn:ietf:params:jmap:mail": "u1", "urn:ietf:params:jmap:submission": "u1" },
        "username": "ann@example.com",
        "apiUrl": "https://api.example.com/jmap/api/",
        "downloadUrl": "https://www.example.com/jmap/download/{accountId}/{blobId}/{name}?type={type}",
        "uploadUrl": "/jmap/upload/{accountId}/",
        "eventSourceUrl": "https://api.example.com/jmap/event/?types={types}&closeafter={closeafter}&ping={ping}",
        "state": "c1"
    }"#;

    const MAILBOXES: &str = r#"{
        "accountId": "u1", "state": "m9", "notFound": [],
        "list": [
            { "id": "P1", "name": "Inbox", "parentId": null, "role": "inbox" },
            { "id": "P2", "name": "Sent Items", "parentId": null, "role": "sent" },
            { "id": "P3", "name": "Projects", "parentId": null, "role": null },
            { "id": "P4", "name": "Monomail", "parentId": "P3", "role": null },
            { "id": "P5", "name": "Old", "parentId": "P4" },
            { "id": "P6", "name": "Everything", "parentId": null, "role": "all" },
            { "id": "P7", "name": "Bin", "parentId": null, "role": "trash" }
        ]
    }"#;

    const EMAIL: &str = r#"{
        "id": "M1", "blobId": "B1", "threadId": "T1",
        "mailboxIds": { "P1": true, "P4": true, "Pgone": true },
        "keywords": { "$seen": true, "$Flagged": true, "$forwarded": true, "custom": true },
        "size": 2048, "receivedAt": "2026-12-01T10:00:00Z", "preview": "Are you free at noon?",
        "header:From:asRaw": " Ann Lee <ann@example.com>",
        "header:To:asRaw": " me@example.org,\r\n \"Doe, Jo\" <jo@example.net>",
        "header:Cc:asRaw": null,
        "header:Subject:asRaw": " =?UTF-8?Q?Lunch=3F?=",
        "header:Date:asRaw": " Tue, 1 Dec 2026 10:00:00 +0000",
        "header:Message-ID:asRaw": " <a1@example.com>",
        "header:In-Reply-To:asRaw": " <a0@example.com>",
        "header:References:asRaw": " <z@example.com> <a0@example.com>"
    }"#;

    fn mailboxes() -> Vec<JMailbox> {
        serde_json::from_str::<GetResponse<JMailbox>>(MAILBOXES)
            .unwrap()
            .list
    }

    fn store_with_boxes() -> (Store, AccountId, HashMap<String, MailboxId>) {
        let store = Store::memory().unwrap();
        let account = AccountId("a".into());
        let boxes = store
            .set_mailboxes(&account, &remote_mailboxes(&mailboxes()))
            .unwrap()
            .into_iter()
            .map(|m| (m.remote, m.id))
            .collect();
        (store, account, boxes)
    }

    #[test]
    fn the_session_names_the_mail_account_and_its_urls() {
        let s = parse_session(SESSION.as_bytes(), "https://api.example.com/jmap/session").unwrap();
        assert_eq!(s.account_id, "u1");
        assert_eq!(s.submission_account_id, "u1");
        assert_eq!(s.api_url, "https://api.example.com/jmap/api/");
        assert_eq!(
            s.upload_url,
            "https://api.example.com/jmap/upload/{accountId}/"
        );
        assert_eq!(s.using, vec![CORE, MAIL, SUBMISSION]);
        assert_eq!((s.max_get, s.max_calls), (500, 16));
        assert_eq!(
            expand(
                &s.download_url,
                &[
                    ("accountId", "u1"),
                    ("blobId", "B 1"),
                    ("type", "message/rfc822"),
                    ("name", "m.eml")
                ]
            ),
            "https://www.example.com/jmap/download/u1/B%201/m.eml?type=message%2Frfc822"
        );
        assert!(s.event_source_url.unwrap().contains("{closeafter}"));
    }

    #[test]
    fn a_session_without_mail_is_unsupported() {
        let e = parse_session(br#"{"capabilities":{},"primaryAccounts":{},"apiUrl":"","downloadUrl":"","uploadUrl":""}"#, "https://x/")
            .unwrap_err();
        assert_eq!(e.code, ErrorCode::Unsupported);
    }

    #[test]
    fn mailboxes_nest_by_parent_and_keep_their_roles() {
        let boxes = remote_mailboxes(&mailboxes());
        let path = |id: &str| boxes.iter().find(|b| b.remote == id).unwrap();
        assert_eq!(path("P1").role, Role::Inbox);
        assert_eq!(path("P2").role, Role::Sent);
        assert_eq!(path("P2").path, "Sent Items");
        assert_eq!(path("P4").path, "Projects/Monomail");
        assert_eq!(path("P5").path, "Projects/Monomail/Old");
        assert_eq!(path("P5").name, "Old");
        assert_eq!(path("P5").role, Role::Custom);
        assert_eq!(path("P6").role, Role::All);
        assert_eq!(path("P7").role, Role::Trash);
        assert!(boxes.iter().all(|b| !b.is_label));
    }

    #[test]
    fn a_parent_loop_does_not_hang() {
        let list: Vec<JMailbox> = serde_json::from_str(
            r#"[{"id":"a","name":"A","parentId":"b"},{"id":"b","name":"B","parentId":"a"}]"#,
        )
        .unwrap();
        assert_eq!(remote_mailboxes(&list)[0].path, "B/A");
    }

    #[test]
    fn an_email_becomes_incoming_with_its_flags_and_mailboxes() {
        let (_store, _, boxes) = store_with_boxes();
        let email: JEmail = serde_json::from_str(EMAIL).unwrap();
        let incoming = incoming(&email, &boxes, None);
        assert_eq!(incoming.remote, "M1");
        assert!(!incoming.complete);
        assert_eq!(
            incoming.flags,
            Flags {
                seen: true,
                flagged: true,
                forwarded: true,
                ..Flags::default()
            }
        );
        let mut expected = vec![(boxes["P1"], None), (boxes["P4"], None)];
        expected.sort_unstable();
        assert_eq!(incoming.mailboxes, expected);
        assert_eq!(incoming.thread.as_deref(), Some("T1"));
        assert_eq!(incoming.received, Some(1_796_119_200));
        assert_eq!(incoming.size, 2048);
        assert_eq!(incoming.preview.as_deref(), Some("Are you free at noon?"));
        assert!(incoming_complete_with_body(&email, &boxes));
    }

    fn incoming_complete_with_body(email: &JEmail, boxes: &HashMap<String, MailboxId>) -> bool {
        let full = incoming(email, boxes, Some(b"Subject: x\r\n\r\nbody\r\n".to_vec()));
        full.complete && full.raw.ends_with(b"body\r\n")
    }

    #[test]
    fn header_only_raw_parses_back() {
        let email: JEmail = serde_json::from_str(EMAIL).unwrap();
        let raw = header_only(&email);
        assert!(raw.ends_with(b"\r\n\r\n"));
        assert!(!String::from_utf8_lossy(&raw).contains("Cc:"));
        let parsed = crate::mime::parse(&raw).unwrap();
        assert_eq!(parsed.subject, "Lunch?");
        assert_eq!(parsed.from.email, "ann@example.com");
        assert_eq!(parsed.from.name.as_deref(), Some("Ann Lee"));
        assert_eq!(parsed.to.len(), 2);
        assert_eq!(parsed.to[1].name.as_deref(), Some("Doe, Jo"));
        assert_eq!(parsed.date, 1_796_119_200);
        assert_eq!(parsed.message_id.as_deref(), Some("a1@example.com"));
        assert_eq!(parsed.in_reply_to.as_deref(), Some("a0@example.com"));
        assert_eq!(parsed.references, vec!["z@example.com", "a0@example.com"]);
    }

    #[test]
    fn recording_an_email_follows_it_between_mailboxes() {
        let (store, account, boxes) = store_with_boxes();
        let mut email: JEmail = serde_json::from_str(EMAIL).unwrap();
        let id = record(&store, &account, &incoming(&email, &boxes, None))
            .unwrap()
            .unwrap();
        assert_eq!(store.memberships(id).unwrap().len(), 2);

        email.mailbox_ids = Some(HashMap::from([("P7".to_string(), true)]));
        email.keywords = Some(HashMap::new());
        assert_eq!(
            record(&store, &account, &incoming(&email, &boxes, None)).unwrap(),
            Some(id)
        );
        assert_eq!(store.memberships(id).unwrap(), vec![(boxes["P7"], None)]);
        assert!(!store.flags(id).unwrap().seen);

        email.mailbox_ids = Some(HashMap::from([("Pgone".to_string(), true)]));
        assert_eq!(
            record(&store, &account, &incoming(&email, &boxes, None)).unwrap(),
            None
        );
        assert_eq!(store.by_remote(&account, "M1").unwrap(), None);
    }

    #[test]
    fn method_errors_become_sentences() {
        let r: Responses = serde_json::from_str(
            r#"{"methodResponses":[
                ["error",{"type":"cannotCalculateChanges"},"c"],
                ["Email/set",{"notUpdated":{"M1":{"type":"notFound","description":"No such email."}}},"u"],
                ["Email/set",{"notDestroyed":{"M1":{"type":"notFound"}}},"d"]
            ],"sessionState":"x"}"#,
        )
        .unwrap();
        assert_eq!(r.error("c").map(|e| e.0), Some("cannotCalculateChanges"));
        let e = r.get::<ChangesResponse>("c", "Email/changes").unwrap_err();
        assert_eq!(e.code, ErrorCode::Server);
        assert_eq!(
            e.message,
            "The server couldn't do Email/changes: cannotCalculateChanges."
        );
        let e = r
            .get::<SetResponse>("u", "Email/set")
            .unwrap()
            .check("move the message")
            .unwrap_err();
        assert_eq!(
            e.message,
            "The server wouldn't move the message: No such email."
        );
        assert!(
            r.get::<SetResponse>("d", "Email/set")
                .unwrap()
                .check("delete the message")
                .is_ok()
        );
    }

    #[test]
    fn sync_state_round_trips_and_ignores_others() {
        let state = SyncState {
            mailbox: Some("m1".into()),
            email: Some("e1".into()),
        };
        assert_eq!(SyncState::parse(&state.encode()), state);
        assert_eq!(SyncState::parse("42"), SyncState::default());
    }

    #[test]
    fn push_counts_only_changes_past_what_was_synced() {
        let known = SyncState {
            mailbox: Some("m1".into()),
            email: Some("e1".into()),
        };
        let same = r#"{"@type":"StateChange","changed":{"u1":{"Email":"e1","Mailbox":"m1","Thread":"t2"}}}"#;
        let newer = r#"{"@type":"StateChange","changed":{"u1":{"Email":"e2"}}}"#;
        let other = r#"{"@type":"StateChange","changed":{"u2":{"Email":"e2"}}}"#;
        assert!(!changed_since(same, "u1", &known));
        assert!(changed_since(newer, "u1", &known));
        assert!(!changed_since(other, "u1", &known));
        assert!(!changed_since("{}", "u1", &known));
        assert!(changed_since(same, "u1", &SyncState::default()));
    }

    #[test]
    fn flag_changes_patch_keywords() {
        let patch = keyword_patch(&FlagChange {
            seen: Some(true),
            flagged: Some(false),
            ..FlagChange::default()
        });
        assert_eq!(
            Value::Object(patch),
            json!({ "keywords/$seen": true, "keywords/$flagged": null })
        );
    }
}
