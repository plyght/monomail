//! Reading mail: list_accounts, list_mailboxes, search_mail, read_message,
//! read_thread, get_attachment and contacts.

use super::Call;
use crate::html;
use crate::mcp::contract::{Code, Reply, ToolError, path, utc};
use crate::mcp::session::Session;
use crate::model::{
    AccountId, Address, MailboxId, Message, MessageId, Role, Summary, ThreadId, Unsubscribe,
};
use crate::search;
use crate::service::Mail;
use crate::store::{List, View};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Serialize, JsonSchema)]
pub struct AccountOut {
    pub id: AccountId,
    /// What the sidebar calls it.
    pub label: String,
    pub name: String,
    pub email: String,
    /// Other addresses it sends as.
    pub aliases: Vec<Address>,
    /// IMAP, JMAP or Gmail.
    pub protocol: String,
    /// A message can be in several mailboxes at once (Gmail, JMAP).
    pub uses_labels: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListAccounts {}

#[derive(Serialize, JsonSchema)]
pub struct Accounts {
    pub accounts: Vec<AccountOut>,
    /// Unread messages in the inboxes, as the app's badge counts them.
    pub unread_inbox: u32,
    /// How long send waits before a message goes, in seconds.
    pub undo_send_seconds: u32,
}

impl Call for ListAccounts {
    type Out = Accounts;

    fn run(self, session: &mut Session) -> Result<Reply<Accounts>, ToolError> {
        let mail = &session.mail;
        let accounts: Vec<AccountOut> = mail
            .accounts()
            .into_iter()
            .map(|account| AccountOut {
                protocol: Mail::protocol_name(&account).into(),
                uses_labels: crate::actions::uses_labels(&account),
                id: account.id,
                label: account.label,
                name: account.name,
                email: account.email,
                aliases: account.aliases,
            })
            .collect();
        let unread_inbox = mail.unread()?;
        let undo_send_seconds = mail.settings().undo_send;
        let mut text: String = accounts
            .iter()
            .map(|a| {
                format!(
                    "{}: {} <{}> ({}, {})\n",
                    a.id,
                    a.label,
                    a.email,
                    a.protocol,
                    if a.uses_labels { "labels" } else { "folders" }
                )
            })
            .collect();
        if accounts.is_empty() {
            text.push_str("No accounts. The user adds them in Monomail's window.\n");
        }
        text.push_str(&format!(
            "{unread_inbox} unread in the inboxes. Undo Send waits {undo_send_seconds} s.\n"
        ));
        Ok(Reply::new(
            text,
            Accounts {
                accounts,
                unread_inbox,
                undo_send_seconds,
            },
        ))
    }
}

#[derive(Serialize, JsonSchema)]
pub struct MailboxOut {
    pub id: MailboxId,
    pub account: AccountId,
    pub name: String,
    /// The full path, `/`-separated.
    pub path: String,
    pub role: Role,
    pub unread: u32,
    pub total: u32,
    /// A Gmail or JMAP label: its messages also live elsewhere.
    pub is_label: bool,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListMailboxes {
    /// Only this account's; every account's if none.
    account: Option<AccountId>,
}

#[derive(Serialize, JsonSchema)]
pub struct Mailboxes {
    pub mailboxes: Vec<MailboxOut>,
}

impl Call for ListMailboxes {
    type Out = Mailboxes;

    fn run(self, session: &mut Session) -> Result<Reply<Mailboxes>, ToolError> {
        if let Some(account) = &self.account {
            session.mail.account(account)?;
        }
        let mailboxes: Vec<MailboxOut> = session
            .mail
            .mailboxes(self.account.as_ref())?
            .into_iter()
            .map(|b| MailboxOut {
                id: b.id,
                account: b.account,
                name: b.name,
                path: b.path,
                role: b.role,
                unread: b.unread,
                total: b.total,
                is_label: b.is_label,
            })
            .collect();
        let text = mailboxes
            .iter()
            .map(|b| {
                let role = if b.role == Role::Custom {
                    String::new()
                } else {
                    format!(" [{}]", role_word(b.role))
                };
                format!(
                    "{} {}: {}{role}, {} unread of {}\n",
                    b.id, b.account, b.path, b.unread, b.total
                )
            })
            .collect::<String>();
        Ok(Reply::new(text, Mailboxes { mailboxes }))
    }
}

fn role_word(role: Role) -> String {
    serde_json::to_value(role)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// One message in a list.
#[derive(Serialize, JsonSchema)]
pub struct MessageSummary {
    pub id: MessageId,
    /// Its conversation, for read_thread.
    pub thread: ThreadId,
    pub account: AccountId,
    pub mailbox: MailboxId,
    /// The mailbox's name.
    pub mailbox_name: String,
    /// Other folders and labels it's in, by name.
    pub labels: Vec<String>,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub snippet: String,
    /// RFC 3339, UTC.
    pub date: String,
    /// In a threaded list: whether any message in the conversation is.
    pub unread: bool,
    pub starred: bool,
    pub has_attachments: bool,
    /// Messages in its conversation, in this list.
    pub thread_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snoozed_until: Option<String>,
}

impl MessageSummary {
    fn of(s: Summary, names: &HashMap<MailboxId, String>) -> Self {
        Self {
            id: s.id,
            thread: s.thread,
            mailbox_name: names.get(&s.mailbox).cloned().unwrap_or_default(),
            account: s.account,
            mailbox: s.mailbox,
            labels: s.labels,
            from: s.from,
            to: s.to,
            subject: s.subject,
            snippet: s.snippet,
            date: utc(s.date),
            unread: !s.flags.seen,
            starred: s.flags.flagged,
            has_attachments: s.has_attachments,
            thread_count: s.thread_count,
            snoozed_until: s.snoozed_until.map(utc),
        }
    }

    /// `12 2026-12-01T10:00:00Z Ann <ann@x.org>: Plan (3) unread starred attachment`
    fn line(&self) -> String {
        let mut line = format!(
            "{} {} {}: {}",
            self.id,
            self.date,
            self.from,
            if self.subject.is_empty() {
                "(no subject)"
            } else {
                &self.subject
            }
        );
        if self.thread_count > 1 {
            line.push_str(&format!(" ({})", self.thread_count));
        }
        for (on, word) in [
            (self.unread, "unread"),
            (self.starred, "starred"),
            (self.has_attachments, "attachment"),
        ] {
            if on {
                line.push(' ');
                line.push_str(word);
            }
        }
        if !self.mailbox_name.is_empty() {
            line.push_str(&format!(" in {}", self.mailbox_name));
        }
        line.push('\n');
        line
    }
}

fn mailbox_names(mail: &Mail) -> Result<HashMap<MailboxId, String>, ToolError> {
    Ok(mail
        .mailboxes(None)?
        .into_iter()
        .map(|b| (b.id, b.path))
        .collect())
}

/// A list the window's sidebar shows.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ViewName {
    /// Every account's inbox, without snoozed mail.
    Inbox,
    /// Starred anywhere but the Trash and Junk.
    Starred,
    Snoozed,
    Drafts,
    Sent,
    Archive,
    AllMail,
    Junk,
    Trash,
    Important,
    /// Everything but the Trash and Junk.
    Everything,
}

impl ViewName {
    fn view(self) -> View {
        let role = |role| View::Role { role };
        match self {
            ViewName::Inbox => role(Role::Inbox),
            ViewName::Starred => View::Starred,
            ViewName::Snoozed => View::Snoozed,
            ViewName::Drafts => role(Role::Drafts),
            ViewName::Sent => role(Role::Sent),
            ViewName::Archive => role(Role::Archive),
            ViewName::AllMail => role(Role::All),
            ViewName::Junk => role(Role::Junk),
            ViewName::Trash => role(Role::Trash),
            ViewName::Important => role(Role::Important),
            ViewName::Everything => View::Everything,
        }
    }
}

const fn default_limit() -> usize {
    25
}

const MOST: usize = 200;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchMail {
    /// In the search field's syntax; empty lists everything in view or mailbox.
    #[serde(default)]
    text: String,
    /// A list from the sidebar. Not with mailbox.
    view: Option<ViewName>,
    /// A mailbox id from list_mailboxes. Not with view.
    mailbox: Option<MailboxId>,
    /// One row per conversation; the user's setting if none.
    threaded: Option<bool>,
    /// At most 200.
    #[serde(default = "default_limit")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct Found {
    pub messages: Vec<MessageSummary>,
    /// The offset of the next page, when there's more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

impl Call for SearchMail {
    type Out = Found;

    fn run(self, session: &mut Session) -> Result<Reply<Found>, ToolError> {
        let mail = &session.mail;
        let view = match (self.view, self.mailbox) {
            (Some(_), Some(_)) => {
                return Err(ToolError::invalid("Give view or mailbox, not both."));
            }
            (Some(view), None) => Some(view.view()),
            (None, Some(id)) => {
                mail.store().mailbox(id).map_err(|_| {
                    ToolError::new(Code::NotFound, format!("There's no mailbox {id}."))
                })?;
                Some(View::Mailbox { id })
            }
            (None, None) => None,
        };
        if self.limit == 0 || self.limit > MOST {
            return Err(ToolError::invalid(format!("limit is 1 to {MOST}.")));
        }
        let list = List {
            view,
            query: search::parse(&self.text, crate::now()),
            threaded: self.threaded.unwrap_or(mail.settings().threaded),
            limit: self.limit + 1,
            offset: self.offset,
            after: None,
        };
        let mut found = mail.list(&list)?;
        let next_offset = (found.len() > self.limit).then_some(self.offset + self.limit);
        found.truncate(self.limit);
        let names = mailbox_names(mail)?;
        let messages: Vec<MessageSummary> = found
            .into_iter()
            .map(|s| MessageSummary::of(s, &names))
            .collect();
        let mut text: String = messages.iter().map(MessageSummary::line).collect();
        if messages.is_empty() {
            text = "No messages.\n".into();
        }
        if let Some(next) = next_offset {
            text.push_str(&format!("More: offset {next}.\n"));
        }
        Ok(Reply::new(
            text,
            Found {
                messages,
                next_offset,
            },
        ))
    }
}

#[derive(Serialize, JsonSchema)]
pub struct AttachmentOut {
    /// What get_attachment takes.
    pub index: usize,
    pub name: String,
    pub mime: String,
    pub size: usize,
    /// Shown in the body rather than listed.
    pub inline: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct InviteOut {
    /// REQUEST, CANCEL, REPLY…
    pub method: String,
    pub summary: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// As the invitation writes it, such as 20261210T150000Z.
    pub start: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub organizer: Option<String>,
}

/// A message to read.
#[derive(Serialize, JsonSchema)]
pub struct MessageOut {
    #[serde(flatten)]
    pub summary: MessageSummary,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    /// The Message-ID header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Plain text; an HTML-only message's HTML as text.
    pub body: String,
    /// Whether body came from the text part or the HTML part.
    pub body_from: BodyFrom,
    /// The body was cut at max_chars.
    pub truncated: bool,
    pub attachments: Vec<AttachmentOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite: Option<InviteOut>,
    /// How unsubscribe would leave its list: one_click, mail or web.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unsubscribe: Option<String>,
    pub encrypted: bool,
    pub signed: bool,
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum BodyFrom {
    Text,
    Html,
    None,
}

impl MessageOut {
    fn of(message: Message, max_chars: usize, names: &HashMap<MailboxId, String>) -> Self {
        let (body, body_from) = match (&message.text, &message.html) {
            (Some(text), _) if !text.trim().is_empty() => (text.clone(), BodyFrom::Text),
            (_, Some(html)) => (html::to_text(html), BodyFrom::Html),
            (Some(text), None) => (text.clone(), BodyFrom::Text),
            (None, None) => (String::new(), BodyFrom::None),
        };
        let (body, truncated) = match body.char_indices().nth(max_chars) {
            Some((at, _)) => (body[..at].to_string(), true),
            None => (body, false),
        };
        Self {
            cc: message.cc,
            bcc: message.bcc,
            reply_to: message.reply_to,
            message_id: message.message_id,
            body,
            body_from,
            truncated,
            attachments: message
                .attachments
                .into_iter()
                .map(|a| AttachmentOut {
                    index: a.index,
                    name: a.name,
                    mime: a.mime,
                    size: a.size,
                    inline: a.inline,
                })
                .collect(),
            invite: message.invite.map(|i| InviteOut {
                method: i.method,
                summary: i.summary,
                location: i.location,
                start: i.start,
                end: i.end,
                organizer: i.organizer,
            }),
            unsubscribe: message.unsubscribe.map(|u| {
                match u {
                    Unsubscribe::OneClick(_) => "one_click",
                    Unsubscribe::Mail(_) => "mail",
                    Unsubscribe::Web(_) => "web",
                }
                .into()
            }),
            encrypted: message.security.encrypted,
            signed: message.security.signed,
            summary: MessageSummary::of(message.summary, names),
        }
    }

    fn text(&self) -> String {
        let s = &self.summary;
        let list = |people: &[Address]| {
            people
                .iter()
                .map(Address::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut text = format!(
            "Message {} (thread {}) in {}\nFrom: {}\n",
            s.id, s.thread, s.mailbox_name, s.from
        );
        for (name, people) in [
            ("To", &s.to),
            ("Cc", &self.cc),
            ("Reply-To", &self.reply_to),
        ] {
            if !people.is_empty() {
                text.push_str(&format!("{name}: {}\n", list(people)));
            }
        }
        text.push_str(&format!("Date: {}\nSubject: {}\n", s.date, s.subject));
        let mut state: Vec<&str> = Vec::new();
        for (on, word) in [
            (s.unread, "unread"),
            (s.starred, "starred"),
            (self.encrypted, "encrypted"),
            (self.signed, "signed"),
        ] {
            if on {
                state.push(word);
            }
        }
        if !state.is_empty() || !s.labels.is_empty() {
            text.push_str(&format!(
                "State: {}\n",
                state
                    .into_iter()
                    .map(str::to_owned)
                    .chain(s.labels.iter().cloned())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for a in &self.attachments {
            text.push_str(&format!(
                "Attachment {}: {} ({}, {} bytes){}\n",
                a.index,
                a.name,
                a.mime,
                a.size,
                if a.inline { " inline" } else { "" }
            ));
        }
        if let Some(invite) = &self.invite {
            text.push_str(&format!(
                "Invitation: {} at {}",
                invite.summary, invite.start
            ));
            if let Some(location) = &invite.location {
                text.push_str(&format!(" in {location}"));
            }
            text.push_str(" (rsvp answers it)\n");
        }
        if let Some(how) = &self.unsubscribe {
            text.push_str(&format!("Unsubscribe: {how}\n"));
        }
        text.push('\n');
        text.push_str(&self.body);
        if self.truncated {
            text.push_str("\n[cut at max_chars]");
        }
        text.push('\n');
        text
    }
}

const fn default_max_chars() -> usize {
    20_000
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadMessage {
    /// A message id from search_mail.
    message: MessageId,
    /// Cut the body after this many characters.
    #[serde(default = "default_max_chars")]
    max_chars: usize,
}

impl Call for ReadMessage {
    type Out = MessageOut;

    fn run(self, session: &mut Session) -> Result<Reply<MessageOut>, ToolError> {
        let message = session.mail.message(self.message)?;
        let out = MessageOut::of(message, self.max_chars, &mailbox_names(&session.mail)?);
        Ok(Reply::new(out.text(), out))
    }
}

const fn default_thread_chars() -> usize {
    4_000
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadThread {
    /// Any message in the conversation. Give this or thread.
    message: Option<MessageId>,
    /// The thread id search_mail gives.
    thread: Option<ThreadId>,
    /// Cut each body after this many characters.
    #[serde(default = "default_thread_chars")]
    max_chars: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct Thread {
    pub thread: ThreadId,
    /// Oldest first.
    pub messages: Vec<MessageOut>,
}

impl Call for ReadThread {
    type Out = Thread;

    fn run(self, session: &mut Session) -> Result<Reply<Thread>, ToolError> {
        let mail = &session.mail;
        let thread = match (self.message, self.thread) {
            (Some(message), None) => mail.thread_of(message)?,
            (None, Some(thread)) => thread,
            _ => return Err(ToolError::invalid("Give message or thread.")),
        };
        let summaries = mail.thread(thread)?;
        if summaries.is_empty() {
            return Err(ToolError::new(
                Code::NotFound,
                format!("There's no thread {thread}."),
            ));
        }
        let names = mailbox_names(mail)?;
        let messages = summaries
            .into_iter()
            .map(|s| Ok(MessageOut::of(mail.message(s.id)?, self.max_chars, &names)))
            .collect::<Result<Vec<_>, ToolError>>()?;
        let text = messages
            .iter()
            .map(MessageOut::text)
            .collect::<Vec<_>>()
            .join("\n---\n\n");
        Ok(Reply::new(text, Thread { thread, messages }))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetAttachment {
    message: MessageId,
    /// The attachment's index, as read_message lists it.
    index: usize,
    /// The folder to save it in, absolute or from ~.
    folder: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Saved {
    /// Where the file is.
    pub path: String,
    pub name: String,
    pub mime: String,
    pub size: usize,
}

impl Call for GetAttachment {
    type Out = Saved;

    fn run(self, session: &mut Session) -> Result<Reply<Saved>, ToolError> {
        let folder = path(&self.folder)?;
        if !folder.is_dir() {
            return Err(ToolError::new(
                Code::NotFound,
                format!("{} isn't a folder.", folder.display()),
            ));
        }
        let (attachment, _) = session.mail.attachment(self.message, self.index)?;
        let saved = session
            .mail
            .save_attachment(self.message, self.index, &folder)?;
        let path = saved.display().to_string();
        Ok(Reply::new(
            format!("{path}\n"),
            Saved {
                path,
                name: attachment.name,
                mime: attachment.mime,
                size: attachment.size,
            },
        ))
    }
}

const fn default_contacts() -> usize {
    20
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Contacts {
    /// The start of a name or address; empty lists the most frequent.
    #[serde(default)]
    prefix: String,
    #[serde(default = "default_contacts")]
    limit: usize,
}

#[derive(Serialize, JsonSchema)]
pub struct ContactOut {
    pub email: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// How often the user has written to them.
    pub uses: u32,
}

#[derive(Serialize, JsonSchema)]
pub struct ContactList {
    pub contacts: Vec<ContactOut>,
}

impl Call for Contacts {
    type Out = ContactList;

    fn run(self, session: &mut Session) -> Result<Reply<ContactList>, ToolError> {
        let contacts: Vec<ContactOut> = session
            .mail
            .contacts(&self.prefix, self.limit.min(MOST))?
            .into_iter()
            .map(|c| ContactOut {
                email: c.email,
                name: c.name,
                uses: c.uses,
            })
            .collect();
        let text: String = contacts
            .iter()
            .map(|c| {
                format!(
                    "{}\n",
                    Address {
                        name: c.name.clone(),
                        email: c.email.clone()
                    }
                )
            })
            .collect();
        Ok(Reply::new(
            if text.is_empty() {
                "No contacts.\n".into()
            } else {
                text
            },
            ContactList { contacts },
        ))
    }
}
