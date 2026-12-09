//! The local copy of every account's mail, in one SQLite file. The window
//! and every MCP server open it at once; WAL lets them read while the sync
//! writes.
//!
//! A message is one row per account and server id. IMAP keeps a copy per
//! folder, so its id is the folder and UID; JMAP and Gmail keep one message in
//! several mailboxes or labels, which `memberships` records.

use crate::mime::{self, Parsed};
use crate::model::*;
use crate::search::{self, Query};
use crate::{Error, Result};
use rusqlite::{Connection, OptionalExtension, Row, params, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};
use std::path::Path;

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS mailboxes (
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    remote TEXT NOT NULL,
    name TEXT NOT NULL,
    path TEXT NOT NULL,
    role TEXT NOT NULL,
    is_label INTEGER NOT NULL DEFAULT 0,
    color TEXT,
    state TEXT,
    UNIQUE(account, remote)
);
CREATE TABLE IF NOT EXISTS threads (id INTEGER PRIMARY KEY, account TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS thread_keys (
    account TEXT NOT NULL,
    key TEXT NOT NULL,
    thread INTEGER NOT NULL,
    PRIMARY KEY(account, key)
);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    remote TEXT NOT NULL,
    thread INTEGER NOT NULL,
    message_id TEXT,
    subject TEXT NOT NULL DEFAULT '',
    from_name TEXT,
    from_email TEXT NOT NULL DEFAULT '',
    recipients TEXT NOT NULL DEFAULT '{}',
    date INTEGER NOT NULL DEFAULT 0,
    snippet TEXT NOT NULL DEFAULT '',
    seen INTEGER NOT NULL DEFAULT 0,
    flagged INTEGER NOT NULL DEFAULT 0,
    answered INTEGER NOT NULL DEFAULT 0,
    forwarded INTEGER NOT NULL DEFAULT 0,
    draft INTEGER NOT NULL DEFAULT 0,
    has_attachments INTEGER NOT NULL DEFAULT 0,
    attachment_names TEXT NOT NULL DEFAULT '',
    size INTEGER NOT NULL DEFAULT 0,
    raw BLOB,
    complete INTEGER NOT NULL DEFAULT 0,
    list_id TEXT,
    snoozed_until INTEGER,
    UNIQUE(account, remote)
);
CREATE INDEX IF NOT EXISTS messages_thread ON messages(thread);
CREATE INDEX IF NOT EXISTS messages_date ON messages(date DESC);
CREATE TABLE IF NOT EXISTS memberships (
    message INTEGER NOT NULL,
    mailbox INTEGER NOT NULL,
    uid INTEGER,
    PRIMARY KEY(message, mailbox)
);
CREATE INDEX IF NOT EXISTS memberships_mailbox ON memberships(mailbox, uid);
CREATE VIRTUAL TABLE IF NOT EXISTS search USING fts5(
    subject, people, body, attachments,
    tokenize = 'unicode61 remove_diacritics 2'
);
CREATE TABLE IF NOT EXISTS pending (
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    op TEXT NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    error TEXT
);
CREATE TABLE IF NOT EXISTS outbox (
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    raw BLOB NOT NULL,
    envelope TEXT NOT NULL,
    subject TEXT NOT NULL,
    send_at INTEGER NOT NULL,
    state TEXT NOT NULL DEFAULT 'waiting',
    error TEXT,
    reply_to_message INTEGER,
    draft INTEGER
);
CREATE TABLE IF NOT EXISTS drafts (
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    body TEXT NOT NULL,
    updated INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS contacts (
    email TEXT PRIMARY KEY COLLATE NOCASE,
    name TEXT,
    uses INTEGER NOT NULL DEFAULT 0,
    last INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS trusted_senders (email TEXT PRIMARY KEY COLLATE NOCASE);
CREATE TABLE IF NOT EXISTS muted_threads (thread INTEGER PRIMARY KEY);
"#;

/// A mailbox as a backend lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteMailbox {
    pub remote: String,
    pub name: String,
    pub path: String,
    pub role: Role,
    pub is_label: bool,
    pub color: Option<String>,
}

/// A message a backend found.
#[derive(Clone, Debug, Default)]
pub struct Incoming {
    pub remote: String,
    /// The whole message, or only its headers while `complete` is false.
    pub raw: Vec<u8>,
    pub complete: bool,
    pub flags: Flags,
    /// The mailboxes it's in, each with its UID there for IMAP.
    pub mailboxes: Vec<(MailboxId, Option<u32>)>,
    /// The server's thread id, for JMAP and Gmail.
    pub thread: Option<String>,
    /// The server's arrival time, for a message with no Date.
    pub received: Option<i64>,
    pub size: usize,
    /// The server's preview, for a message whose body isn't here yet.
    pub preview: Option<String>,
}

/// Where a list's messages come from.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum View {
    Mailbox {
        id: MailboxId,
    },
    /// Every account's mailbox with this role: the unified Inbox, Sent…
    Role {
        role: Role,
    },
    /// Flagged anywhere but the Trash and Junk.
    Starred,
    Snoozed,
    /// Every message but the Trash's and Junk's.
    Everything,
}

#[derive(Clone, Debug, Default)]
pub struct List {
    pub view: Option<View>,
    pub query: Query,
    /// One row per conversation, its newest message.
    pub threaded: bool,
    pub limit: usize,
    pub offset: usize,
}

/// A change to make on the server, queued until it's made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Flags {
        message: MessageId,
        set: FlagChange,
    },
    Move {
        message: MessageId,
        from: MailboxId,
        to: MailboxId,
    },
    Label {
        message: MessageId,
        mailbox: MailboxId,
        add: bool,
    },
    /// Gone for good, from the Trash.
    Destroy {
        message: MessageId,
    },
    /// Saves a message in a mailbox, such as a sent copy or a draft.
    Append {
        mailbox: MailboxId,
        raw_from_outbox: Option<i64>,
        draft: Option<i64>,
    },
    CreateMailbox {
        name: String,
    },
    RenameMailbox {
        mailbox: MailboxId,
        name: String,
    },
    DeleteMailbox {
        mailbox: MailboxId,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlagChange {
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub answered: Option<bool>,
    pub forwarded: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pending {
    pub id: i64,
    pub account: AccountId,
    pub op: Op,
    pub attempts: u32,
}

/// Who a message goes to, for SMTP's envelope.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub from: String,
    pub to: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Outgoing {
    pub id: i64,
    pub account: AccountId,
    pub raw: Vec<u8>,
    pub envelope: Envelope,
    pub subject: String,
    pub send_at: i64,
    pub state: OutState,
    pub error: Option<String>,
    pub reply_to_message: Option<MessageId>,
    /// The draft it was written as, kept until it's sent so Undo Send can
    /// reopen it.
    pub draft: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutState {
    Waiting,
    Sending,
    Failed,
}

impl OutState {
    fn name(self) -> &'static str {
        match self {
            OutState::Waiting => "waiting",
            OutState::Sending => "sending",
            OutState::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub email: String,
    pub name: Option<String>,
    pub uses: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct Recipients {
    #[serde(default)]
    to: Vec<Address>,
    #[serde(default)]
    cc: Vec<Address>,
    #[serde(default)]
    bcc: Vec<Address>,
    #[serde(default)]
    reply_to: Vec<Address>,
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Inbox => "inbox",
        Role::Drafts => "drafts",
        Role::Sent => "sent",
        Role::Archive => "archive",
        Role::All => "all",
        Role::Junk => "junk",
        Role::Trash => "trash",
        Role::Starred => "starred",
        Role::Important => "important",
        Role::Custom => "custom",
    }
}

fn role_of(name: &str) -> Role {
    Role::parse(name).unwrap_or(Role::Custom)
}

pub struct Store {
    conn: Connection,
}

const SUMMARY_COLUMNS: &str = "m.id, m.account, m.thread, m.subject, m.from_name, m.from_email, \
    m.recipients, m.date, m.snippet, m.seen, m.flagged, m.answered, m.forwarded, m.draft, \
    m.has_attachments, m.snoozed_until";

impl Store {
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| Error::new(crate::ErrorCode::Store, e.to_string()))?;
        }
        Store::setup(Connection::open(path)?)
    }

    pub fn memory() -> Result<Store> {
        Store::setup(Connection::open_in_memory()?)
    }

    fn setup(conn: Connection) -> Result<Store> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store { conn })
    }

    /// Runs `f` in one transaction, for a sync's batch of changes.
    pub fn batch<T>(&self, f: impl FnOnce(&Store) -> Result<T>) -> Result<T> {
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        match f(self) {
            Ok(value) => {
                self.conn.execute_batch("COMMIT")?;
                Ok(value)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    // Mailboxes

    /// Makes the account's mailboxes these, keeping the rows of the ones that
    /// stay so their messages stay put. Returns them with their ids.
    pub fn set_mailboxes(
        &self,
        account: &AccountId,
        remote: &[RemoteMailbox],
    ) -> Result<Vec<Mailbox>> {
        for m in remote {
            self.conn.execute(
                "INSERT INTO mailboxes (account, remote, name, path, role, is_label, color)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(account, remote) DO UPDATE SET
                   name = excluded.name, path = excluded.path, role = excluded.role,
                   is_label = excluded.is_label, color = excluded.color",
                params![
                    account.0,
                    m.remote,
                    m.name,
                    m.path,
                    role_name(m.role),
                    m.is_label,
                    m.color
                ],
            )?;
        }
        let existing = self.mailboxes(Some(account))?;
        for gone in existing
            .iter()
            .filter(|m| !remote.iter().any(|r| r.remote == m.remote))
        {
            self.forget_mailbox(gone.id)?;
        }
        self.mailboxes(Some(account))
    }

    fn forget_mailbox(&self, mailbox: MailboxId) -> Result<()> {
        self.conn
            .execute("DELETE FROM memberships WHERE mailbox = ?1", [mailbox])?;
        self.conn
            .execute("DELETE FROM mailboxes WHERE id = ?1", [mailbox])?;
        self.drop_orphans()
    }

    /// Messages in no mailbox are gone from the server.
    fn drop_orphans(&self) -> Result<()> {
        let orphans = "SELECT id FROM messages WHERE id NOT IN (SELECT message FROM memberships)";
        self.conn.execute(
            &format!("DELETE FROM search WHERE rowid IN ({orphans})"),
            [],
        )?;
        self.conn
            .execute(&format!("DELETE FROM messages WHERE id IN ({orphans})"), [])?;
        Ok(())
    }

    /// Every mailbox, or one account's, with its counts, in the sidebar's order.
    pub fn mailboxes(&self, account: Option<&AccountId>) -> Result<Vec<Mailbox>> {
        let now = crate::now();
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.account, b.remote, b.name, b.path, b.role, b.is_label, b.color,
               (SELECT COUNT(*) FROM memberships ms JOIN messages m ON m.id = ms.message
                 WHERE ms.mailbox = b.id AND m.seen = 0
                   AND (m.snoozed_until IS NULL OR m.snoozed_until <= ?2)),
               (SELECT COUNT(*) FROM memberships ms WHERE ms.mailbox = b.id)
             FROM mailboxes b WHERE (?1 IS NULL OR b.account = ?1)",
        )?;
        let mut out: Vec<Mailbox> = stmt
            .query_map(params![account.map(|a| &a.0), now], |r| {
                Ok(Mailbox {
                    id: r.get(0)?,
                    account: AccountId(r.get(1)?),
                    remote: r.get(2)?,
                    name: r.get(3)?,
                    path: r.get(4)?,
                    role: role_of(&r.get::<_, String>(5)?),
                    is_label: r.get(6)?,
                    color: r.get(7)?,
                    unread: r.get(8)?,
                    total: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        out.sort_by(|a, b| {
            (a.role.rank(), a.path.to_lowercase()).cmp(&(b.role.rank(), b.path.to_lowercase()))
        });
        Ok(out)
    }

    pub fn mailbox(&self, id: MailboxId) -> Result<Mailbox> {
        let account: String = self
            .conn
            .query_row("SELECT account FROM mailboxes WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?
            .ok_or_else(|| Error::not_found(format!("no mailbox {id}")))?;
        self.mailboxes(Some(&AccountId(account)))?
            .into_iter()
            .find(|m| m.id == id)
            .ok_or_else(|| Error::not_found(format!("no mailbox {id}")))
    }

    /// The account's mailbox with `role`, if it has one.
    pub fn mailbox_with_role(&self, account: &AccountId, role: Role) -> Result<Option<Mailbox>> {
        Ok(self
            .mailboxes(Some(account))?
            .into_iter()
            .find(|m| m.role == role))
    }

    pub fn mailbox_by_remote(
        &self,
        account: &AccountId,
        remote: &str,
    ) -> Result<Option<MailboxId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM mailboxes WHERE account = ?1 AND remote = ?2",
                params![account.0, remote],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// What a backend remembers between syncs of a mailbox, or of the account
    /// under the mailbox id 0.
    pub fn sync_state(
        &self,
        account: &AccountId,
        mailbox: Option<MailboxId>,
    ) -> Result<Option<String>> {
        match mailbox {
            Some(id) => Ok(self
                .conn
                .query_row("SELECT state FROM mailboxes WHERE id = ?1", [id], |r| {
                    r.get(0)
                })
                .optional()?
                .flatten()),
            None => Ok(self.account_state(account)),
        }
    }

    fn account_state(&self, account: &AccountId) -> Option<String> {
        self.conn
            .query_row(
                "SELECT key FROM thread_keys WHERE account = ?1 AND thread = -1",
                [&account.0],
                |r| r.get::<_, String>(0),
            )
            .optional()
            .ok()
            .flatten()
            .and_then(|key| key.strip_prefix("state:").map(String::from))
    }

    pub fn set_sync_state(
        &self,
        account: &AccountId,
        mailbox: Option<MailboxId>,
        state: &str,
    ) -> Result<()> {
        match mailbox {
            Some(id) => {
                self.conn.execute(
                    "UPDATE mailboxes SET state = ?2 WHERE id = ?1",
                    params![id, state],
                )?;
            }
            None => {
                self.conn.execute(
                    "DELETE FROM thread_keys WHERE account = ?1 AND thread = -1",
                    [&account.0],
                )?;
                self.conn.execute(
                    "INSERT INTO thread_keys (account, key, thread) VALUES (?1, ?2, -1)",
                    params![account.0, format!("state:{state}")],
                )?;
            }
        }
        Ok(())
    }

    // Messages

    /// Stores a message, or updates the one with its server id: its flags,
    /// mailboxes and, if it now has it, its body. Returns its id.
    pub fn upsert(&self, account: &AccountId, incoming: &Incoming) -> Result<MessageId> {
        let existing: Option<(MessageId, bool)> = self
            .conn
            .query_row(
                "SELECT id, complete FROM messages WHERE account = ?1 AND remote = ?2",
                params![account.0, incoming.remote],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let id = match existing {
            Some((id, complete)) => {
                self.set_flags(id, incoming.flags)?;
                if incoming.complete && !complete {
                    self.set_raw(id, &incoming.raw)?;
                }
                id
            }
            None => self.insert(account, incoming)?,
        };
        for (mailbox, uid) in &incoming.mailboxes {
            self.conn.execute(
                "INSERT INTO memberships (message, mailbox, uid) VALUES (?1, ?2, ?3)
                 ON CONFLICT(message, mailbox) DO UPDATE SET uid = excluded.uid",
                params![id, mailbox, uid],
            )?;
        }
        Ok(id)
    }

    fn insert(&self, account: &AccountId, incoming: &Incoming) -> Result<MessageId> {
        let parsed = mime::parse(&incoming.raw).unwrap_or_default();
        let thread = self.thread_for(account, &parsed, incoming.thread.as_deref())?;
        let recipients = serde_json::to_string(&Recipients {
            to: parsed.to.clone(),
            cc: parsed.cc.clone(),
            bcc: parsed.bcc.clone(),
            reply_to: parsed.reply_to.clone(),
        })
        .unwrap_or_default();
        let date = if parsed.date > 0 {
            parsed.date
        } else {
            incoming.received.unwrap_or(0)
        };
        let snippet = if incoming.complete {
            parsed.snippet()
        } else {
            incoming.preview.clone().unwrap_or_default()
        };
        let names: Vec<&str> = parsed
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .map(|a| a.name.as_str())
            .collect();
        self.conn.execute(
            "INSERT INTO messages (account, remote, thread, message_id, subject, from_name, from_email,
               recipients, date, snippet, seen, flagged, answered, forwarded, draft,
               has_attachments, attachment_names, size, raw, complete, list_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)",
            params![
                account.0,
                incoming.remote,
                thread,
                parsed.message_id,
                parsed.subject,
                parsed.from.name,
                parsed.from.email,
                recipients,
                date,
                snippet,
                incoming.flags.seen,
                incoming.flags.flagged,
                incoming.flags.answered,
                incoming.flags.forwarded,
                incoming.flags.draft,
                parsed.has_attachments(),
                names.join(" "),
                incoming.size.max(incoming.raw.len()) as i64,
                incoming.raw,
                incoming.complete,
                parsed.list_id,
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        self.index(id, &parsed, incoming.complete)?;
        for person in std::iter::once(&parsed.from)
            .chain(&parsed.to)
            .chain(&parsed.cc)
        {
            self.learn(person, date, false)?;
        }
        Ok(id)
    }

    fn index(&self, id: MessageId, parsed: &Parsed, complete: bool) -> Result<()> {
        let people: Vec<String> = std::iter::once(&parsed.from)
            .chain(&parsed.to)
            .chain(&parsed.cc)
            .chain(&parsed.bcc)
            .map(|a| format!("{} {}", a.name.as_deref().unwrap_or(""), a.email))
            .collect();
        let body = if complete {
            match (&parsed.text, &parsed.html) {
                (Some(text), _) => text.clone(),
                (None, Some(html)) => crate::html::to_text(html),
                _ => String::new(),
            }
        } else {
            String::new()
        };
        let names: Vec<&str> = parsed.attachments.iter().map(|a| a.name.as_str()).collect();
        self.conn
            .execute("DELETE FROM search WHERE rowid = ?1", [id])?;
        self.conn.execute(
            "INSERT INTO search (rowid, subject, people, body, attachments) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, parsed.subject, people.join(" "), body, names.join(" ")],
        )?;
        Ok(())
    }

    /// The conversation a message belongs to: the server's, or the one any
    /// message it replies to or is replied to by is in.
    fn thread_for(
        &self,
        account: &AccountId,
        parsed: &Parsed,
        server: Option<&str>,
    ) -> Result<ThreadId> {
        let mut keys: Vec<String> = Vec::new();
        if let Some(server) = server {
            keys.push(format!("server:{server}"));
        } else {
            keys.extend(parsed.message_id.iter().cloned());
            keys.extend(parsed.in_reply_to.iter().cloned());
            keys.extend(parsed.references.iter().cloned());
        }
        let mut found: Vec<ThreadId> = Vec::new();
        for key in &keys {
            if let Some(thread) = self
                .conn
                .query_row(
                    "SELECT thread FROM thread_keys WHERE account = ?1 AND key = ?2",
                    params![account.0, key],
                    |r| r.get::<_, ThreadId>(0),
                )
                .optional()?
                && !found.contains(&thread)
            {
                found.push(thread);
            }
        }
        let thread = match found.first() {
            Some(&first) => {
                // A message that joins two conversations merges them.
                for &other in &found[1..] {
                    self.conn.execute(
                        "UPDATE messages SET thread = ?1 WHERE thread = ?2",
                        params![first, other],
                    )?;
                    self.conn.execute(
                        "UPDATE thread_keys SET thread = ?1 WHERE thread = ?2",
                        params![first, other],
                    )?;
                    self.conn
                        .execute("DELETE FROM threads WHERE id = ?1", [other])?;
                }
                first
            }
            None => {
                self.conn
                    .execute("INSERT INTO threads (account) VALUES (?1)", [&account.0])?;
                self.conn.last_insert_rowid()
            }
        };
        for key in keys {
            self.conn.execute(
                "INSERT OR IGNORE INTO thread_keys (account, key, thread) VALUES (?1, ?2, ?3)",
                params![account.0, key, thread],
            )?;
        }
        Ok(thread)
    }

    pub fn set_flags(&self, id: MessageId, flags: Flags) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET seen = ?2, flagged = ?3, answered = ?4, forwarded = ?5, draft = ?6 WHERE id = ?1",
            params![id, flags.seen, flags.flagged, flags.answered, flags.forwarded, flags.draft],
        )?;
        Ok(())
    }

    pub fn change_flags(&self, id: MessageId, change: FlagChange) -> Result<Flags> {
        let mut flags = self.flags(id)?;
        if let Some(v) = change.seen {
            flags.seen = v;
        }
        if let Some(v) = change.flagged {
            flags.flagged = v;
        }
        if let Some(v) = change.answered {
            flags.answered = v;
        }
        if let Some(v) = change.forwarded {
            flags.forwarded = v;
        }
        self.set_flags(id, flags)?;
        Ok(flags)
    }

    pub fn flags(&self, id: MessageId) -> Result<Flags> {
        Ok(self.conn.query_row(
            "SELECT seen, flagged, answered, forwarded, draft FROM messages WHERE id = ?1",
            [id],
            |r| {
                Ok(Flags {
                    seen: r.get(0)?,
                    flagged: r.get(1)?,
                    answered: r.get(2)?,
                    forwarded: r.get(3)?,
                    draft: r.get(4)?,
                })
            },
        )?)
    }

    /// Fills in a message's body once it's fetched.
    pub fn set_raw(&self, id: MessageId, raw: &[u8]) -> Result<()> {
        let parsed = mime::parse(raw).unwrap_or_default();
        let names: Vec<&str> = parsed
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .map(|a| a.name.as_str())
            .collect();
        self.conn.execute(
            "UPDATE messages SET raw = ?2, complete = 1, snippet = ?3, has_attachments = ?4,
               attachment_names = ?5, size = MAX(size, ?6) WHERE id = ?1",
            params![
                id,
                raw,
                parsed.snippet(),
                parsed.has_attachments(),
                names.join(" "),
                raw.len() as i64
            ],
        )?;
        self.index(id, &parsed, true)
    }

    pub fn raw(&self, id: MessageId) -> Result<(Vec<u8>, bool)> {
        Ok(self.conn.query_row(
            "SELECT raw, complete FROM messages WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, Option<Vec<u8>>>(0)?.unwrap_or_default(),
                    r.get(1)?,
                ))
            },
        )?)
    }

    /// The server's id for a message, and its account.
    pub fn remote(&self, id: MessageId) -> Result<(AccountId, String)> {
        Ok(self.conn.query_row(
            "SELECT account, remote FROM messages WHERE id = ?1",
            [id],
            |r| Ok((AccountId(r.get(0)?), r.get(1)?)),
        )?)
    }

    pub fn by_remote(&self, account: &AccountId, remote: &str) -> Result<Option<MessageId>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM messages WHERE account = ?1 AND remote = ?2",
                params![account.0, remote],
                |r| r.get(0),
            )
            .optional()?)
    }

    /// The mailboxes a message is in, with its UID in each.
    pub fn memberships(&self, id: MessageId) -> Result<Vec<(MailboxId, Option<u32>)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT mailbox, uid FROM memberships WHERE message = ?1")?;
        Ok(stmt
            .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Every UID the store has for an IMAP mailbox, with its message.
    pub fn uids(&self, mailbox: MailboxId) -> Result<Vec<(u32, MessageId)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT uid, message FROM memberships WHERE mailbox = ?1 AND uid IS NOT NULL ORDER BY uid")?;
        Ok(stmt
            .query_map([mailbox], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Every message of a mailbox, by server id, for a backend that diffs by id.
    pub fn remotes_in(&self, mailbox: MailboxId) -> Result<Vec<(String, MessageId)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.remote, m.id FROM memberships ms JOIN messages m ON m.id = ms.message WHERE ms.mailbox = ?1",
        )?;
        Ok(stmt
            .query_map([mailbox], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Messages placed in a mailbox here that the server hasn't confirmed:
    /// an IMAP move whose new UID isn't known yet.
    pub fn unconfirmed(&self, mailbox: MailboxId) -> Result<Vec<MessageId>> {
        let mut stmt = self
            .conn
            .prepare("SELECT message FROM memberships WHERE mailbox = ?1 AND uid IS NULL")?;
        Ok(stmt
            .query_map([mailbox], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_to(&self, id: MessageId, mailbox: MailboxId, uid: Option<u32>) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO memberships (message, mailbox, uid) VALUES (?1, ?2, ?3)",
            params![id, mailbox, uid],
        )?;
        Ok(())
    }

    /// Takes a message out of a mailbox; one in no mailbox is gone.
    pub fn remove_from(&self, id: MessageId, mailbox: MailboxId) -> Result<()> {
        self.conn.execute(
            "DELETE FROM memberships WHERE message = ?1 AND mailbox = ?2",
            params![id, mailbox],
        )?;
        self.drop_orphans()
    }

    /// Gone everywhere.
    pub fn forget(&self, id: MessageId) -> Result<()> {
        self.conn
            .execute("DELETE FROM memberships WHERE message = ?1", [id])?;
        self.drop_orphans()
    }

    /// Moves a message's IMAP copy to another folder under a new id, keeping
    /// its row so the window's selection holds.
    pub fn rename_remote(&self, id: MessageId, remote: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET remote = ?2 WHERE id = ?1",
            params![id, remote],
        )?;
        Ok(())
    }

    pub fn snooze(&self, id: MessageId, until: Option<i64>) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET snoozed_until = ?2 WHERE id = ?1",
            params![id, until],
        )?;
        Ok(())
    }

    /// Snoozes that came due, for the inbox to show them again as new.
    pub fn wake_snoozed(&self, now: i64) -> Result<Vec<MessageId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM messages WHERE snoozed_until IS NOT NULL AND snoozed_until <= ?1",
        )?;
        let due: Vec<MessageId> = stmt
            .query_map([now], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in &due {
            self.conn.execute(
                "UPDATE messages SET snoozed_until = NULL, seen = 0 WHERE id = ?1",
                [id],
            )?;
        }
        Ok(due)
    }

    pub fn thread_of(&self, id: MessageId) -> Result<ThreadId> {
        Ok(self
            .conn
            .query_row("SELECT thread FROM messages WHERE id = ?1", [id], |r| {
                r.get(0)
            })?)
    }

    pub fn set_muted(&self, thread: ThreadId, muted: bool) -> Result<()> {
        if muted {
            self.conn.execute(
                "INSERT OR IGNORE INTO muted_threads (thread) VALUES (?1)",
                [thread],
            )?;
        } else {
            self.conn
                .execute("DELETE FROM muted_threads WHERE thread = ?1", [thread])?;
        }
        Ok(())
    }

    pub fn is_muted(&self, thread: ThreadId) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM muted_threads WHERE thread = ?1",
                [thread],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    pub fn list_id(&self, id: MessageId) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT list_id FROM messages WHERE id = ?1", [id], |r| {
                r.get(0)
            })?)
    }

    // Reading

    fn summary(&self, r: &Row) -> rusqlite::Result<Summary> {
        let recipients: Recipients =
            serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
        Ok(Summary {
            id: r.get(0)?,
            account: AccountId(r.get(1)?),
            thread: r.get(2)?,
            mailbox: 0,
            subject: r.get(3)?,
            from: Address {
                name: r.get(4)?,
                email: r.get(5)?,
            },
            to: recipients.to,
            date: r.get(7)?,
            snippet: r.get(8)?,
            flags: Flags {
                seen: r.get(9)?,
                flagged: r.get(10)?,
                answered: r.get(11)?,
                forwarded: r.get(12)?,
                draft: r.get(13)?,
            },
            has_attachments: r.get(14)?,
            snoozed_until: r.get(15)?,
            labels: Vec::new(),
            thread_count: 1,
            send_at: None,
        })
    }

    /// Fills each summary's mailbox and labels.
    fn label(&self, summaries: &mut [Summary], prefer: Option<MailboxId>) -> Result<()> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.name, b.role FROM memberships ms JOIN mailboxes b ON b.id = ms.mailbox
             WHERE ms.message = ?1 ORDER BY b.id",
        )?;
        for s in summaries.iter_mut() {
            let boxes: Vec<(MailboxId, String, String)> = stmt
                .query_map([s.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<_>>()?;
            s.mailbox = prefer
                .filter(|p| boxes.iter().any(|(id, ..)| id == p))
                .or_else(|| boxes.first().map(|(id, ..)| *id))
                .unwrap_or(0);
            s.labels = boxes
                .into_iter()
                .filter(|(id, _, role)| *id != s.mailbox && role == "custom")
                .map(|(_, name, _)| name)
                .collect();
        }
        Ok(())
    }

    /// The messages a list shows, newest first.
    pub fn list(&self, list: &List) -> Result<Vec<Summary>> {
        let now = crate::now();
        let mut wheres: Vec<String> = Vec::new();
        let mut values: Vec<Value> = Vec::new();
        let bind = |v: Value, values: &mut Vec<Value>| {
            values.push(v);
            format!("?{}", values.len())
        };
        let hidden = "m.id NOT IN (SELECT ms.message FROM memberships ms JOIN mailboxes b ON b.id = ms.mailbox WHERE b.role IN ('trash', 'junk'))";
        let not_snoozed = format!("(m.snoozed_until IS NULL OR m.snoozed_until <= {now})");
        let in_role = |role: Role| {
            format!(
                "m.id IN (SELECT ms.message FROM memberships ms JOIN mailboxes b ON b.id = ms.mailbox WHERE b.role = '{}')",
                role_name(role)
            )
        };
        let mut prefer = None;
        match &list.view {
            Some(View::Mailbox { id }) => {
                prefer = Some(*id);
                let p = bind(Value::Integer(*id), &mut values);
                wheres.push(format!(
                    "m.id IN (SELECT message FROM memberships WHERE mailbox = {p})"
                ));
                if self.mailbox(*id).is_ok_and(|b| b.role == Role::Inbox) {
                    wheres.push(not_snoozed.clone());
                }
            }
            Some(View::Role { role }) => {
                wheres.push(in_role(*role));
                if *role == Role::Inbox {
                    wheres.push(not_snoozed.clone());
                }
            }
            Some(View::Starred) => {
                wheres.push("m.flagged = 1".into());
                wheres.push(hidden.into());
            }
            Some(View::Snoozed) => wheres.push(format!("m.snoozed_until > {now}")),
            Some(View::Everything) => wheres.push(hidden.into()),
            None => {
                let q = &list.query;
                if !matches!(q.role(), Some(Role::Trash | Role::Junk)) {
                    wheres.push(hidden.into());
                }
            }
        }
        let q = &list.query;
        if let Some(text) = search::fts(&q.words) {
            let p = bind(Value::Text(text), &mut values);
            wheres.push(format!(
                "m.id IN (SELECT rowid FROM search WHERE search MATCH {p})"
            ));
        }
        for from in &q.from {
            let p = bind(
                Value::Text(format!("%{}%", from.to_lowercase())),
                &mut values,
            );
            wheres.push(format!(
                "(lower(m.from_email) LIKE {p} OR lower(COALESCE(m.from_name, '')) LIKE {p})"
            ));
        }
        for to in &q.to {
            let p = bind(Value::Text(format!("%{}%", to.to_lowercase())), &mut values);
            wheres.push(format!("lower(m.recipients) LIKE {p}"));
        }
        for subject in &q.subject {
            let p = bind(
                Value::Text(format!("%{}%", subject.to_lowercase())),
                &mut values,
            );
            wheres.push(format!("lower(m.subject) LIKE {p}"));
        }
        if q.has_attachment {
            wheres.push("m.has_attachments = 1".into());
        }
        if let Some(name) = &q.filename {
            let p = bind(
                Value::Text(format!("%{}%", name.to_lowercase())),
                &mut values,
            );
            wheres.push(format!("lower(m.attachment_names) LIKE {p}"));
        }
        if let Some(unread) = q.unread {
            wheres.push(format!("m.seen = {}", if unread { 0 } else { 1 }));
        }
        if let Some(starred) = q.starred {
            wheres.push(format!("m.flagged = {}", i32::from(starred)));
        }
        if let Some(after) = q.after {
            wheres.push(format!("m.date >= {after}"));
        }
        if let Some(before) = q.before {
            wheres.push(format!("m.date < {before}"));
        }
        if let Some(larger) = q.larger {
            wheres.push(format!("m.size > {larger}"));
        }
        if let Some(smaller) = q.smaller {
            wheres.push(format!("m.size < {smaller}"));
        }
        if let Some(account) = &q.account {
            let p = bind(Value::Text(account.clone()), &mut values);
            wheres.push(format!("m.account = {p}"));
        }
        for name in q.mailbox.iter().chain(&q.label) {
            match Role::parse(name).filter(|_| q.label.as_ref() != Some(name)) {
                Some(role) => wheres.push(in_role(role)),
                None => {
                    let p = bind(Value::Text(name.to_lowercase()), &mut values);
                    wheres.push(format!(
                        "m.id IN (SELECT ms.message FROM memberships ms JOIN mailboxes b ON b.id = ms.mailbox
                          WHERE lower(b.name) = {p} OR lower(b.path) = {p})"
                    ));
                }
            }
        }
        let filter = if wheres.is_empty() {
            "1".to_string()
        } else {
            wheres.join(" AND ")
        };
        let limit = if list.limit == 0 { 200 } else { list.limit };
        let sql = if list.threaded {
            format!(
                "SELECT {SUMMARY_COLUMNS}, t.n, t.unread, t.starred FROM messages m JOIN (
                   SELECT thread, MAX(date) AS newest, COUNT(*) AS n, MAX(seen = 0) AS unread,
                          MAX(flagged) AS starred
                   FROM messages m WHERE {filter} GROUP BY thread
                 ) t ON t.thread = m.thread AND t.newest = m.date
                 WHERE {filter}
                 GROUP BY m.thread ORDER BY m.date DESC, m.id DESC LIMIT {limit} OFFSET {}",
                list.offset
            )
        } else {
            format!(
                "SELECT {SUMMARY_COLUMNS}, 1, m.seen = 0, m.flagged FROM messages m WHERE {filter}
                 ORDER BY m.date DESC, m.id DESC LIMIT {limit} OFFSET {}",
                list.offset
            )
        };
        let mut stmt = self.conn.prepare(&sql)?;
        let mut out: Vec<Summary> = stmt
            .query_map(params_from_iter(values.iter()), |r| {
                let mut s = self.summary(r)?;
                s.thread_count = r.get(16)?;
                // A conversation reads as unread, or starred, if any of it is.
                s.flags.seen = !r.get::<_, bool>(17)?;
                s.flags.flagged = r.get(18)?;
                Ok(s)
            })?
            .collect::<rusqlite::Result<_>>()?;
        self.label(&mut out, prefer)?;
        Ok(out)
    }

    /// A conversation's messages, oldest first.
    pub fn thread(&self, thread: ThreadId) -> Result<Vec<Summary>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {SUMMARY_COLUMNS} FROM messages m WHERE m.thread = ?1 ORDER BY m.date, m.id"
        ))?;
        let mut out: Vec<Summary> = stmt
            .query_map([thread], |r| self.summary(r))?
            .collect::<rusqlite::Result<_>>()?;
        let count = out.len() as u32;
        for s in &mut out {
            s.thread_count = count;
        }
        self.label(&mut out, None)?;
        Ok(out)
    }

    pub fn summary_of(&self, id: MessageId) -> Result<Summary> {
        let mut out = vec![self.conn.query_row(
            &format!("SELECT {SUMMARY_COLUMNS} FROM messages m WHERE m.id = ?1"),
            [id],
            |r| self.summary(r),
        )?];
        self.label(&mut out, None)?;
        Ok(out.remove(0))
    }

    /// A message to read, if its body is here.
    pub fn message(&self, id: MessageId) -> Result<Option<Message>> {
        let summary = self.summary_of(id)?;
        let (raw, complete) = self.raw(id)?;
        if !complete {
            return Ok(None);
        }
        Ok(Some(Store::message_from(summary, &raw)))
    }

    /// A message read from `raw`, as given, such as decrypted.
    pub fn message_from(summary: Summary, raw: &[u8]) -> Message {
        let parsed = mime::parse(raw).unwrap_or_default();
        Message {
            summary,
            cc: parsed.cc,
            bcc: parsed.bcc,
            reply_to: parsed.reply_to,
            message_id: parsed.message_id,
            in_reply_to: parsed.in_reply_to,
            references: parsed.references,
            text: parsed.text,
            html: parsed.html,
            attachments: parsed.attachments,
            unsubscribe: parsed.unsubscribe,
            security: parsed.security,
            invite: parsed.invite,
        }
    }

    /// Messages whose bodies haven't arrived, newest first, for the sync to
    /// fetch in the background.
    pub fn incomplete(&self, account: &AccountId, limit: usize) -> Result<Vec<MessageId>> {
        let mut stmt = self.conn.prepare(
            "SELECT id FROM messages WHERE account = ?1 AND complete = 0 ORDER BY date DESC LIMIT ?2",
        )?;
        Ok(stmt
            .query_map(params![account.0, limit as i64], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Forgets an account's mail.
    pub fn forget_account(&self, account: &AccountId) -> Result<()> {
        for table in ["pending", "outbox", "drafts"] {
            self.conn.execute(
                &format!("DELETE FROM {table} WHERE account = ?1"),
                [&account.0],
            )?;
        }
        self.conn.execute(
            "DELETE FROM memberships WHERE mailbox IN (SELECT id FROM mailboxes WHERE account = ?1)",
            [&account.0],
        )?;
        self.conn
            .execute("DELETE FROM mailboxes WHERE account = ?1", [&account.0])?;
        self.conn
            .execute("DELETE FROM thread_keys WHERE account = ?1", [&account.0])?;
        self.conn
            .execute("DELETE FROM threads WHERE account = ?1", [&account.0])?;
        self.drop_orphans()
    }

    /// Drops the bodies of messages older than `days`, keeping their rows.
    pub fn trim_bodies(&self, account: &AccountId, days: u32) -> Result<usize> {
        let before = crate::now() - i64::from(days) * 86_400;
        Ok(self.conn.execute(
            "UPDATE messages SET raw = NULL, complete = 0 WHERE account = ?1 AND date < ?2 AND complete = 1",
            params![account.0, before],
        )?)
    }

    // The queue of changes for the server

    pub fn enqueue(&self, account: &AccountId, op: &Op) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO pending (account, op) VALUES (?1, ?2)",
            params![account.0, serde_json::to_string(op).unwrap_or_default()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn pending(&self, account: &AccountId) -> Result<Vec<Pending>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, op, attempts FROM pending WHERE account = ?1 ORDER BY id")?;
        let rows: Vec<(i64, String, u32)> = stmt
            .query_map([&account.0], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, op, attempts)| {
                Some(Pending {
                    id,
                    account: account.clone(),
                    op: serde_json::from_str(&op).ok()?,
                    attempts,
                })
            })
            .collect())
    }

    pub fn done(&self, pending: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM pending WHERE id = ?1", [pending])?;
        Ok(())
    }

    pub fn failed(&self, pending: i64, error: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE pending SET attempts = attempts + 1, error = ?2 WHERE id = ?1",
            params![pending, error],
        )?;
        Ok(())
    }

    /// Drops a queued change that hasn't gone out, for Undo.
    pub fn unqueue(&self, pending: i64) -> Result<bool> {
        Ok(self
            .conn
            .execute("DELETE FROM pending WHERE id = ?1", [pending])?
            > 0)
    }

    // The outbox

    pub fn queue_send(&self, out: &Outgoing) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO outbox (account, raw, envelope, subject, send_at, state, reply_to_message, draft)
             VALUES (?1, ?2, ?3, ?4, ?5, 'waiting', ?6, ?7)",
            params![
                out.account.0,
                out.raw,
                serde_json::to_string(&out.envelope).unwrap_or_default(),
                out.subject,
                out.send_at,
                out.reply_to_message,
                out.draft,
            ],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn outbox(&self) -> Result<Vec<Outgoing>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account, raw, envelope, subject, send_at, state, error, reply_to_message, draft
             FROM outbox ORDER BY send_at",
        )?;
        Ok(stmt
            .query_map([], |r| {
                Ok(Outgoing {
                    id: r.get(0)?,
                    account: AccountId(r.get(1)?),
                    raw: r.get(2)?,
                    envelope: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or(Envelope {
                        from: String::new(),
                        to: Vec::new(),
                    }),
                    subject: r.get(4)?,
                    send_at: r.get(5)?,
                    state: match r.get::<_, String>(6)?.as_str() {
                        "sending" => OutState::Sending,
                        "failed" => OutState::Failed,
                        _ => OutState::Waiting,
                    },
                    error: r.get(7)?,
                    reply_to_message: r.get(8)?,
                    draft: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn outgoing(&self, id: i64) -> Result<Outgoing> {
        self.outbox()?
            .into_iter()
            .find(|o| o.id == id)
            .ok_or_else(|| Error::not_found("that message already went out"))
    }

    /// Claims a waiting message for sending, so two processes never both
    /// send it. False when someone else got it, or it was cancelled.
    pub fn claim_send(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "UPDATE outbox SET state = 'sending' WHERE id = ?1 AND state = 'waiting'",
            [id],
        )? == 1)
    }

    pub fn set_send_state(&self, id: i64, state: OutState, error: Option<&str>) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET state = ?2, error = ?3 WHERE id = ?1",
            params![id, state.name(), error],
        )?;
        Ok(())
    }

    pub fn reschedule(&self, id: i64, send_at: i64) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET send_at = ?2, state = 'waiting', error = NULL WHERE id = ?1 AND state != 'sending'",
            params![id, send_at],
        )?;
        Ok(())
    }

    /// Takes a message out of the outbox, for Undo Send or once it's sent.
    /// False when it's already on its way.
    pub fn unsend(&self, id: i64) -> Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM outbox WHERE id = ?1 AND state != 'sending'",
            [id],
        )? == 1)
    }

    pub fn sent(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM outbox WHERE id = ?1", [id])?;
        Ok(())
    }

    // Drafts, kept here as JSON until they're sent

    pub fn save_draft(&self, id: Option<i64>, account: &AccountId, body: &str) -> Result<i64> {
        let now = crate::now();
        match id {
            Some(id)
                if self.conn.execute(
                    "UPDATE drafts SET account = ?2, body = ?3, updated = ?4 WHERE id = ?1",
                    params![id, account.0, body, now],
                )? == 1 =>
            {
                Ok(id)
            }
            _ => {
                self.conn.execute(
                    "INSERT INTO drafts (account, body, updated) VALUES (?1, ?2, ?3)",
                    params![account.0, body, now],
                )?;
                Ok(self.conn.last_insert_rowid())
            }
        }
    }

    pub fn drafts(&self) -> Result<Vec<(i64, AccountId, String, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, account, body, updated FROM drafts ORDER BY updated DESC")?;
        Ok(stmt
            .query_map([], |r| {
                Ok((r.get(0)?, AccountId(r.get(1)?), r.get(2)?, r.get(3)?))
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn draft(&self, id: i64) -> Result<(AccountId, String)> {
        Ok(self.conn.query_row(
            "SELECT account, body FROM drafts WHERE id = ?1",
            [id],
            |r| Ok((AccountId(r.get(0)?), r.get(1)?)),
        )?)
    }

    pub fn discard_draft(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM drafts WHERE id = ?1", [id])?;
        Ok(())
    }

    // Contacts, learned from mail

    /// Remembers someone, counting a use when the user wrote to them.
    pub fn learn(&self, person: &Address, when: i64, wrote: bool) -> Result<()> {
        if person.email.is_empty()
            || person.email.contains("noreply")
            || person.email.contains("no-reply")
        {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO contacts (email, name, uses, last) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(email) DO UPDATE SET
               name = COALESCE(excluded.name, contacts.name),
               uses = contacts.uses + excluded.uses,
               last = MAX(contacts.last, excluded.last)",
            params![person.email, person.name, i32::from(wrote), when],
        )?;
        Ok(())
    }

    /// People whose name or address starts a word with `prefix`, the ones
    /// written to most first.
    pub fn contacts(&self, prefix: &str, limit: usize) -> Result<Vec<Contact>> {
        let like = format!("{}%", prefix.to_lowercase());
        let word = format!("% {}%", prefix.to_lowercase());
        let mut stmt = self.conn.prepare(
            "SELECT email, name, uses FROM contacts
             WHERE lower(email) LIKE ?1 OR lower(COALESCE(name, '')) LIKE ?1 OR lower(COALESCE(name, '')) LIKE ?2
             ORDER BY uses DESC, last DESC LIMIT ?3",
        )?;
        Ok(stmt
            .query_map(params![like, word, limit as i64], |r| {
                Ok(Contact {
                    email: r.get(0)?,
                    name: r.get(1)?,
                    uses: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    // Senders whose remote images load

    pub fn trust_sender(&self, email: &str, trusted: bool) -> Result<()> {
        if trusted {
            self.conn.execute(
                "INSERT OR IGNORE INTO trusted_senders (email) VALUES (?1)",
                [email],
            )?;
        } else {
            self.conn
                .execute("DELETE FROM trusted_senders WHERE email = ?1", [email])?;
        }
        Ok(())
    }

    pub fn trusts(&self, email: &str) -> Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM trusted_senders WHERE email = ?1",
                [email],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// The total unread in every inbox, for the Dock's badge.
    pub fn unread_inbox(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            &format!(
                "SELECT COUNT(DISTINCT m.thread) FROM messages m JOIN memberships ms ON ms.message = m.id
                 JOIN mailboxes b ON b.id = ms.mailbox
                 WHERE b.role = 'inbox' AND m.seen = 0 AND (m.snoozed_until IS NULL OR m.snoozed_until <= {})",
                crate::now()
            ),
            [],
            |r| r.get(0),
        )?)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn raw(
        id: &str,
        subject: &str,
        from: &str,
        date: &str,
        reply_to: Option<&str>,
        body: &str,
    ) -> Vec<u8> {
        let mut out = format!(
            "From: {from}\r\nTo: me@example.org\r\nSubject: {subject}\r\nDate: {date}\r\nMessage-ID: <{id}>\r\n"
        );
        if let Some(parent) = reply_to {
            out.push_str(&format!(
                "In-Reply-To: <{parent}>\r\nReferences: <{parent}>\r\n"
            ));
        }
        out.push_str(&format!("\r\n{body}\r\n"));
        out.into_bytes()
    }

    pub fn incoming(remote: &str, raw: Vec<u8>, mailbox: MailboxId) -> Incoming {
        Incoming {
            remote: remote.into(),
            raw,
            complete: true,
            mailboxes: vec![(mailbox, Some(remote.len() as u32))],
            ..Incoming::default()
        }
    }

    pub fn boxes() -> Vec<RemoteMailbox> {
        [
            ("INBOX", Role::Inbox),
            ("Sent", Role::Sent),
            ("Trash", Role::Trash),
            ("Receipts", Role::Custom),
        ]
        .into_iter()
        .map(|(name, role)| RemoteMailbox {
            remote: name.into(),
            name: name.into(),
            path: name.into(),
            role,
            is_label: false,
            color: None,
        })
        .collect()
    }

    #[test]
    fn replies_join_their_conversation_and_lists_show_its_newest() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let boxes = store.set_mailboxes(&a, &boxes()).unwrap();
        let inbox = boxes[0].id;
        let first = store
            .upsert(
                &a,
                &incoming(
                    "1",
                    raw(
                        "m1@x",
                        "Plan",
                        "Ann <ann@x.org>",
                        "Mon, 1 Dec 2026 10:00:00 +0000",
                        None,
                        "first",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        let reply = store
            .upsert(
                &a,
                &incoming(
                    "2",
                    raw(
                        "m2@x",
                        "Re: Plan",
                        "Bob <bob@y.org>",
                        "Mon, 1 Dec 2026 11:00:00 +0000",
                        Some("m1@x"),
                        "second",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        store
            .upsert(
                &a,
                &incoming(
                    "33",
                    raw(
                        "m3@x",
                        "Other",
                        "Cy <cy@z.org>",
                        "Mon, 1 Dec 2026 09:00:00 +0000",
                        None,
                        "third budget",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        assert_eq!(
            store.thread_of(first).unwrap(),
            store.thread_of(reply).unwrap()
        );
        let threads = store
            .list(&List {
                view: Some(View::Mailbox { id: inbox }),
                threaded: true,
                ..List::default()
            })
            .unwrap();
        assert_eq!(threads.len(), 2);
        assert_eq!(threads[0].id, reply);
        assert_eq!(threads[0].thread_count, 2);
        assert!(!threads[0].flags.seen);
        assert_eq!(store.mailbox(inbox).unwrap().unread, 3);
        let found = store
            .list(&List {
                query: search::parse("budg", 0),
                ..List::default()
            })
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].subject, "Other");
        let from = store
            .list(&List {
                query: search::parse("from:bob", 0),
                ..List::default()
            })
            .unwrap();
        assert_eq!(from[0].id, reply);
        assert_eq!(store.contacts("an", 5).unwrap()[0].email, "ann@x.org");
    }

    #[test]
    fn a_reply_arriving_first_still_joins_its_parent() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let inbox = store.set_mailboxes(&a, &boxes()).unwrap()[0].id;
        let reply = store
            .upsert(
                &a,
                &incoming(
                    "2",
                    raw(
                        "m2@x",
                        "Re: Plan",
                        "b@y.org",
                        "Mon, 1 Dec 2026 11:00:00 +0000",
                        Some("m1@x"),
                        "r",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        let first = store
            .upsert(
                &a,
                &incoming(
                    "1",
                    raw(
                        "m1@x",
                        "Plan",
                        "a@x.org",
                        "Mon, 1 Dec 2026 10:00:00 +0000",
                        None,
                        "f",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        assert_eq!(
            store.thread_of(first).unwrap(),
            store.thread_of(reply).unwrap()
        );
        assert_eq!(
            store.thread(store.thread_of(first).unwrap()).unwrap().len(),
            2
        );
    }

    #[test]
    fn trash_hides_from_search_and_starred_and_a_removed_message_goes() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let boxes = store.set_mailboxes(&a, &boxes()).unwrap();
        let (inbox, trash) = (
            boxes[0].id,
            boxes.iter().find(|b| b.role == Role::Trash).unwrap().id,
        );
        let id = store
            .upsert(
                &a,
                &incoming(
                    "1",
                    raw(
                        "m1@x",
                        "Plan",
                        "a@x.org",
                        "Mon, 1 Dec 2026 10:00:00 +0000",
                        None,
                        "f",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        store
            .change_flags(
                id,
                FlagChange {
                    flagged: Some(true),
                    ..FlagChange::default()
                },
            )
            .unwrap();
        assert_eq!(
            store
                .list(&List {
                    view: Some(View::Starred),
                    ..List::default()
                })
                .unwrap()
                .len(),
            1
        );
        store.add_to(id, trash, None).unwrap();
        store.remove_from(id, inbox).unwrap();
        assert!(
            store
                .list(&List {
                    view: Some(View::Starred),
                    ..List::default()
                })
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .list(&List {
                    query: search::parse("plan", 0),
                    ..List::default()
                })
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .list(&List {
                    query: search::parse("plan in:trash", 0),
                    ..List::default()
                })
                .unwrap()
                .len(),
            1
        );
        store.remove_from(id, trash).unwrap();
        assert!(store.summary_of(id).is_err());
    }

    #[test]
    fn snoozed_mail_leaves_the_inbox_until_it_wakes() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let inbox = store.set_mailboxes(&a, &boxes()).unwrap()[0].id;
        let id = store
            .upsert(
                &a,
                &incoming(
                    "1",
                    raw(
                        "m1@x",
                        "Plan",
                        "a@x.org",
                        "Mon, 1 Dec 2026 10:00:00 +0000",
                        None,
                        "f",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        store.snooze(id, Some(crate::now() + 3600)).unwrap();
        let inbox_list = List {
            view: Some(View::Role { role: Role::Inbox }),
            ..List::default()
        };
        assert!(store.list(&inbox_list).unwrap().is_empty());
        assert_eq!(
            store
                .list(&List {
                    view: Some(View::Snoozed),
                    ..List::default()
                })
                .unwrap()
                .len(),
            1
        );
        assert_eq!(store.wake_snoozed(crate::now() + 7200).unwrap(), vec![id]);
        assert_eq!(store.list(&inbox_list).unwrap().len(), 1);
    }

    #[test]
    fn the_outbox_is_claimed_once_and_undone_only_before_sending() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let out = Outgoing {
            id: 0,
            account: a,
            raw: b"x".to_vec(),
            envelope: Envelope {
                from: "me@x".into(),
                to: vec!["you@y".into()],
            },
            subject: "Hi".into(),
            send_at: 10,
            state: OutState::Waiting,
            error: None,
            reply_to_message: None,
            draft: None,
        };
        let first = store.queue_send(&out).unwrap();
        let second = store.queue_send(&out).unwrap();
        assert!(store.unsend(first).unwrap());
        assert!(store.claim_send(second).unwrap());
        assert!(!store.claim_send(second).unwrap());
        assert!(!store.unsend(second).unwrap());
    }

    #[test]
    fn sync_state_is_kept_per_mailbox_and_per_account() {
        let store = Store::memory().unwrap();
        let a = AccountId("a".into());
        let inbox = store.set_mailboxes(&a, &boxes()).unwrap()[0].id;
        store.set_sync_state(&a, Some(inbox), "uv:1").unwrap();
        store.set_sync_state(&a, None, "h:9").unwrap();
        store.set_sync_state(&a, None, "h:10").unwrap();
        assert_eq!(
            store.sync_state(&a, Some(inbox)).unwrap().as_deref(),
            Some("uv:1")
        );
        assert_eq!(store.sync_state(&a, None).unwrap().as_deref(), Some("h:10"));
    }
}
