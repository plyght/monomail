//! What `--json` prints. Field names are a promise to scripts and agents:
//! add to them, never rename or remove.

use crate::output::iso;
use crate::resolve::cursor;
use monomail_core::accounts::Account;
use monomail_core::compose::Draft;
use monomail_core::model::{
    AccountId, Address, Attachment, Mailbox, MailboxId, Message, MessageId, Role, Summary,
    ThreadId, Unsubscribe,
};
use monomail_core::service::Mail;
use monomail_core::store::{OutState, Outgoing};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Serialize)]
pub struct AccountOut {
    pub id: AccountId,
    pub label: String,
    pub name: String,
    pub email: String,
    pub aliases: Vec<Address>,
    /// `IMAP`, `JMAP` or `Gmail`.
    pub protocol: &'static str,
    /// Whether a message can be in several mailboxes at once.
    pub uses_labels: bool,
}

impl AccountOut {
    pub fn of(account: &Account) -> AccountOut {
        AccountOut {
            id: account.id.clone(),
            label: account.label.clone(),
            name: account.name.clone(),
            email: account.email.clone(),
            aliases: account.aliases.clone(),
            protocol: Mail::protocol_name(account),
            uses_labels: monomail_core::actions::uses_labels(account),
        }
    }
}

#[derive(Serialize)]
pub struct MailboxOut {
    pub id: MailboxId,
    pub account: AccountId,
    pub name: String,
    pub path: String,
    /// `inbox`, `sent`, `archive`, `trash`, `junk`, `drafts`, `all`,
    /// `starred`, `important`, or `custom`.
    pub role: Role,
    pub unread: u32,
    pub total: u32,
    pub is_label: bool,
}

impl MailboxOut {
    pub fn of(b: &Mailbox) -> MailboxOut {
        MailboxOut {
            id: b.id,
            account: b.account.clone(),
            name: b.title().to_string(),
            path: b.path.clone(),
            role: b.role,
            unread: b.unread,
            total: b.total,
            is_label: b.is_label,
        }
    }
}

/// One row of a list.
#[derive(Serialize)]
pub struct MessageRow {
    pub id: MessageId,
    pub thread: ThreadId,
    pub account: AccountId,
    pub mailbox_id: MailboxId,
    /// The mailbox's name, as the sidebar shows it.
    pub mailbox: String,
    pub labels: Vec<String>,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub snippet: String,
    /// RFC 3339, UTC.
    pub date: String,
    pub unread: bool,
    pub starred: bool,
    pub answered: bool,
    pub has_attachments: bool,
    /// Messages in its conversation, in this list.
    pub thread_count: u32,
    pub snoozed_until: Option<String>,
    /// Pass the last row's to `--cursor` for the next page.
    pub cursor: String,
}

impl MessageRow {
    pub fn of(s: &Summary, names: &HashMap<MailboxId, String>) -> MessageRow {
        MessageRow {
            id: s.id,
            thread: s.thread,
            account: s.account.clone(),
            mailbox_id: s.mailbox,
            mailbox: names.get(&s.mailbox).cloned().unwrap_or_default(),
            labels: s.labels.clone(),
            from: s.from.clone(),
            to: s.to.clone(),
            subject: s.subject.clone(),
            snippet: s.snippet.clone(),
            date: iso(s.date),
            unread: !s.flags.seen,
            starred: s.flags.flagged,
            answered: s.flags.answered,
            has_attachments: s.has_attachments,
            thread_count: s.thread_count,
            snoozed_until: s.snoozed_until.map(iso),
            cursor: cursor(s.date, s.id),
        }
    }
}

/// Mailbox names by id, for rows.
pub fn mailbox_names(mail: &Mail) -> HashMap<MailboxId, String> {
    mail.mailboxes(None)
        .unwrap_or_default()
        .into_iter()
        .map(|b| (b.id, b.title().to_string()))
        .collect()
}

#[derive(Serialize)]
pub struct AttachmentOut {
    /// The number `mm attachments save --index` takes.
    pub index: usize,
    pub name: String,
    pub mime: String,
    pub size: usize,
    /// Shown inside the message rather than listed.
    pub inline: bool,
}

impl AttachmentOut {
    pub fn of(a: &Attachment) -> AttachmentOut {
        AttachmentOut {
            index: a.index,
            name: a.name.clone(),
            mime: a.mime.clone(),
            size: a.size,
            inline: a.inline,
        }
    }
}

#[derive(Serialize)]
pub struct UnsubscribeOut {
    /// `one_click`, `web` or `mail`.
    pub kind: &'static str,
    pub url: String,
}

#[derive(Serialize)]
pub struct InviteOut {
    pub summary: String,
    pub start: String,
    pub end: Option<String>,
    pub location: Option<String>,
    pub organizer: Option<String>,
    pub method: String,
}

#[derive(Serialize)]
pub struct MessageOut {
    #[serde(flatten)]
    pub row: MessageRow,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    /// The body as text, made from the HTML when there's no text part.
    pub text: String,
    /// The sanitized HTML, with `--html`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html: Option<String>,
    /// Remote images held back in `html`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_blocked: Option<usize>,
    pub attachments: Vec<AttachmentOut>,
    pub unsubscribe: Option<UnsubscribeOut>,
    pub invite: Option<InviteOut>,
    pub encrypted: bool,
    pub signed: bool,
    /// Whether the signature checked out, when there is one and a key.
    pub verified: Option<bool>,
}

impl MessageOut {
    pub fn of(m: &Message, names: &HashMap<MailboxId, String>) -> MessageOut {
        MessageOut {
            row: MessageRow::of(&m.summary, names),
            cc: m.cc.clone(),
            bcc: m.bcc.clone(),
            reply_to: m.reply_to.clone(),
            message_id: m.message_id.clone(),
            in_reply_to: m.in_reply_to.clone(),
            text: body_text(m),
            html: None,
            remote_blocked: None,
            attachments: m.attachments.iter().map(AttachmentOut::of).collect(),
            unsubscribe: m.unsubscribe.as_ref().map(|u| match u {
                Unsubscribe::OneClick(url) => UnsubscribeOut {
                    kind: "one_click",
                    url: url.clone(),
                },
                Unsubscribe::Web(url) => UnsubscribeOut {
                    kind: "web",
                    url: url.clone(),
                },
                Unsubscribe::Mail(url) => UnsubscribeOut {
                    kind: "mail",
                    url: url.clone(),
                },
            }),
            invite: m.invite.as_ref().map(|i| InviteOut {
                summary: i.summary.clone(),
                start: i.start.clone(),
                end: i.end.clone(),
                location: i.location.clone(),
                organizer: i.organizer.clone(),
                method: i.method.clone(),
            }),
            encrypted: m.security.encrypted,
            signed: m.security.signed,
            verified: m.security.verified,
        }
    }
}

/// A message's text: its text part, or its HTML made plain.
pub fn body_text(m: &Message) -> String {
    m.text
        .clone()
        .or_else(|| m.html.as_deref().map(monomail_core::html::to_text))
        .unwrap_or_default()
}

/// The result of a change to messages.
#[derive(Serialize)]
pub struct ActionOut {
    /// `archive`, `trash`, `read`… as the command is named.
    pub action: String,
    /// The ids given.
    pub ids: Vec<MessageId>,
    /// As a person reads it: "Archived 2 conversations".
    pub message: String,
    /// Pass to `mm undo`; none when there's nothing to undo.
    pub undo_id: Option<String>,
    /// Whether the server has the change yet.
    pub synced: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

#[derive(Serialize)]
pub struct DraftOut {
    pub id: Option<i64>,
    pub account: AccountId,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub body: String,
    pub attachments: Vec<DraftAttachmentOut>,
    /// `new`, `reply`, `reply_all` or `forward`.
    pub kind: monomail_core::compose::Kind,
    /// The message it answers or forwards.
    pub original: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated: Option<String>,
}

#[derive(Serialize)]
pub struct DraftAttachmentOut {
    pub name: String,
    pub mime: String,
    pub size: usize,
}

impl DraftOut {
    pub fn of(d: &Draft, updated: Option<i64>) -> DraftOut {
        DraftOut {
            id: d.id,
            account: d.account.clone(),
            from: d.from.clone(),
            to: d.to.clone(),
            cc: d.cc.clone(),
            bcc: d.bcc.clone(),
            subject: d.subject.clone(),
            body: d.body.clone(),
            attachments: d
                .attachments
                .iter()
                .map(|a| DraftAttachmentOut {
                    name: a.name.clone(),
                    mime: a.mime.clone(),
                    size: a.size,
                })
                .collect(),
            kind: d.kind,
            original: d.original,
            updated: updated.map(iso),
        }
    }
}

#[derive(Serialize)]
pub struct OutboxOut {
    pub id: i64,
    pub account: AccountId,
    pub subject: String,
    pub to: Vec<String>,
    /// RFC 3339, UTC.
    pub send_at: String,
    /// `waiting`, `sending` or `failed`.
    pub state: &'static str,
    pub error: Option<String>,
    /// The draft it reopens as when cancelled.
    pub draft: Option<i64>,
}

impl OutboxOut {
    pub fn of(o: &Outgoing) -> OutboxOut {
        OutboxOut {
            id: o.id,
            account: o.account.clone(),
            subject: o.subject.clone(),
            to: o.envelope.to.clone(),
            send_at: iso(o.send_at),
            state: state_name(o.state),
            error: o.error.clone(),
            draft: o.draft,
        }
    }
}

pub fn state_name(state: OutState) -> &'static str {
    match state {
        OutState::Waiting => "waiting",
        OutState::Sending => "sending",
        OutState::Failed => "failed",
    }
}

/// What a send came to.
#[derive(Serialize)]
pub struct SentOut {
    /// The outbox id while it waits, for `mm outbox cancel`.
    pub outbox_id: i64,
    /// `sent`, `scheduled` (for `--at`), or `queued` (with `--offline`, or
    /// when the server didn't answer in time).
    pub status: &'static str,
    pub subject: String,
    pub to: Vec<String>,
    /// RFC 3339, UTC.
    pub send_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}
