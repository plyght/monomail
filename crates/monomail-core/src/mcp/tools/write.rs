//! Writing mail: compose_draft, update_draft, list_drafts, discard_draft,
//! send, cancel_send, list_outbox and retry_send.

use super::Call;
use crate::compose::{Draft, Kind};
use crate::mcp::contract::{Code, Reply, ToolError, parse_time, path, utc};
use crate::mcp::session::Session;
use crate::model::{AccountId, Address, MessageId};
use crate::service::{Mail, When};
use crate::store::OutState;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// A draft as saved, and what stands in its way.
#[derive(Serialize, JsonSchema)]
pub struct Drafted {
    /// What update_draft, send and discard_draft take.
    pub id: i64,
    pub draft: Draft,
    /// What stops it being sent, if anything.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// The body mentions an attachment but none is attached.
    pub forgot_attachment: bool,
}

impl Drafted {
    fn of(id: i64, mut draft: Draft) -> Self {
        draft.id = Some(id);
        Self {
            id,
            problem: draft.problem(),
            forgot_attachment: draft.forgot_attachment(),
            draft,
        }
    }

    fn text(&self) -> String {
        let d = &self.draft;
        let list = |people: &[Address]| {
            people
                .iter()
                .map(Address::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut text = format!(
            "Draft {} ({}), from {}\n",
            self.id,
            kind_word(d.kind),
            d.from
        );
        for (name, people) in [("To", &d.to), ("Cc", &d.cc), ("Bcc", &d.bcc)] {
            if !people.is_empty() {
                text.push_str(&format!("{name}: {}\n", list(people)));
            }
        }
        text.push_str(&format!("Subject: {}\n", d.subject));
        for a in &d.attachments {
            text.push_str(&format!(
                "Attachment: {} ({}, {} bytes)\n",
                a.name, a.mime, a.size
            ));
        }
        if let Some(problem) = &self.problem {
            text.push_str(&format!("Can't send yet: {problem}\n"));
        }
        if self.forgot_attachment {
            text.push_str("The body mentions an attachment, but none is attached.\n");
        }
        text.push('\n');
        text.push_str(&d.body);
        text.push('\n');
        text
    }
}

fn kind_word(kind: Kind) -> &'static str {
    match kind {
        Kind::New => "new",
        Kind::Reply => "reply",
        Kind::ReplyAll => "reply all",
        Kind::Forward => "forward",
    }
}

/// `Name <a@b>` or `a@b`, each of which may hold several split by commas.
fn addresses(texts: &[String]) -> Result<Vec<Address>, ToolError> {
    let mut out = Vec::new();
    for text in texts {
        let found = Address::parse_list(text);
        if found.is_empty() {
            return Err(ToolError::invalid(format!(
                "“{text}” isn't an email address."
            )));
        }
        out.extend(found);
    }
    Ok(out)
}

fn attach(mail: &Mail, draft: &mut Draft, files: &[String]) -> Result<(), ToolError> {
    for file in files {
        mail.attach(draft, path(file)?)?;
    }
    Ok(())
}

/// One of the account's own addresses.
fn identity(mail: &Mail, account: &AccountId, from: &str) -> Result<Address, ToolError> {
    let wanted = Address::parse(from)
        .ok_or_else(|| ToolError::invalid(format!("“{from}” isn't an email address.")))?;
    mail.identities(account)?
        .into_iter()
        .find(|a| a.email.eq_ignore_ascii_case(&wanted.email))
        .ok_or_else(|| {
            ToolError::invalid(format!(
                "{account} can't send as {}; list_accounts shows its addresses.",
                wanted.email
            ))
        })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ComposeDraft {
    #[serde(default)]
    kind: Kind,
    /// The message to reply to or forward; not for new.
    message: Option<MessageId>,
    /// For new: the account to send from; the first if none.
    account: Option<AccountId>,
    /// One of the account's addresses to send from.
    from: Option<String>,
    /// Each `Name <a@b>` or `a@b`.
    to: Option<Vec<String>>,
    cc: Option<Vec<String>>,
    bcc: Option<Vec<String>>,
    subject: Option<String>,
    /// What you write, in plain text; goes above the signature and any quoted text.
    #[serde(default)]
    body: String,
    /// Files to attach, by absolute or ~ path.
    #[serde(default)]
    attach: Vec<String>,
}

impl Call for ComposeDraft {
    type Out = Drafted;

    fn run(self, session: &mut Session) -> Result<Reply<Drafted>, ToolError> {
        let mail = &session.mail;
        let mut draft = match (self.kind, self.message) {
            (Kind::New, None) => mail.new_draft(self.account.as_ref())?,
            (Kind::New, Some(_)) => {
                return Err(ToolError::invalid(
                    "A new message takes no message; use reply, reply_all or forward.",
                ));
            }
            (_, None) => {
                return Err(ToolError::invalid(
                    "reply, reply_all and forward need message.",
                ));
            }
            (_, Some(_)) if self.account.is_some() => {
                return Err(ToolError::invalid(
                    "A reply or forward goes from the message's account; leave out account.",
                ));
            }
            (Kind::Reply, Some(message)) => mail.reply(message, false)?,
            (Kind::ReplyAll, Some(message)) => mail.reply(message, true)?,
            (Kind::Forward, Some(message)) => mail.forward(message)?,
        };
        if let Some(from) = &self.from {
            draft.from = identity(mail, &draft.account, from)?;
        }
        if let Some(to) = &self.to {
            draft.to = addresses(to)?;
        }
        if let Some(cc) = &self.cc {
            draft.cc = addresses(cc)?;
        }
        if let Some(bcc) = &self.bcc {
            draft.bcc = addresses(bcc)?;
        }
        if let Some(subject) = self.subject {
            draft.subject = subject;
        }
        if !self.body.is_empty() {
            draft.body = format!("{}{}", self.body.trim_end(), draft.body);
        }
        attach(mail, &mut draft, &self.attach)?;
        let id = mail.save_draft(&draft)?;
        let out = Drafted::of(id, draft);
        Ok(Reply::new(out.text(), out))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateDraft {
    /// The draft's id.
    draft: i64,
    /// One of the account's addresses to send from.
    from: Option<String>,
    /// Replaces the recipients; each `Name <a@b>` or `a@b`.
    to: Option<Vec<String>>,
    cc: Option<Vec<String>>,
    bcc: Option<Vec<String>>,
    subject: Option<String>,
    /// Replaces the whole body, signature and quoted text included.
    body: Option<String>,
    /// Files to add, by absolute or ~ path.
    #[serde(default)]
    attach: Vec<String>,
    /// Attachments to drop, by name.
    #[serde(default)]
    remove_attachments: Vec<String>,
}

impl Call for UpdateDraft {
    type Out = Drafted;

    fn run(self, session: &mut Session) -> Result<Reply<Drafted>, ToolError> {
        let mail = &session.mail;
        let mut draft = mail.draft(self.draft)?;
        if let Some(from) = &self.from {
            draft.from = identity(mail, &draft.account, from)?;
        }
        if let Some(to) = &self.to {
            draft.to = addresses(to)?;
        }
        if let Some(cc) = &self.cc {
            draft.cc = addresses(cc)?;
        }
        if let Some(bcc) = &self.bcc {
            draft.bcc = addresses(bcc)?;
        }
        if let Some(subject) = self.subject {
            draft.subject = subject;
        }
        if let Some(body) = self.body {
            draft.body = body;
        }
        for name in &self.remove_attachments {
            let before = draft.attachments.len();
            draft.attachments.retain(|a| &a.name != name);
            if draft.attachments.len() == before {
                return Err(ToolError::new(
                    Code::NotFound,
                    format!("The draft has no attachment named {name}."),
                ));
            }
        }
        attach(mail, &mut draft, &self.attach)?;
        let id = mail.save_draft(&draft)?;
        let out = Drafted::of(id, draft);
        Ok(Reply::new(out.text(), out))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDrafts {}

#[derive(Serialize, JsonSchema)]
pub struct Drafts {
    pub drafts: Vec<Drafted>,
}

impl Call for ListDrafts {
    type Out = Drafts;

    fn run(self, session: &mut Session) -> Result<Reply<Drafts>, ToolError> {
        let drafts: Vec<Drafted> = session
            .mail
            .drafts()?
            .into_iter()
            .filter_map(|draft| Some(Drafted::of(draft.id?, draft)))
            .collect();
        let text: String = drafts
            .iter()
            .map(|d| {
                let to = d
                    .draft
                    .to
                    .iter()
                    .map(|a| a.email.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let subject = if d.draft.subject.is_empty() {
                    "(no subject)"
                } else {
                    &d.draft.subject
                };
                format!(
                    "{} {}: {subject} to {}\n",
                    d.id,
                    kind_word(d.draft.kind),
                    if to.is_empty() { "no one yet" } else { &to }
                )
            })
            .collect();
        Ok(Reply::new(
            if text.is_empty() {
                "No drafts.\n".into()
            } else {
                text
            },
            Drafts { drafts },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiscardDraft {
    draft: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct Discarded {
    pub draft: i64,
}

impl Call for DiscardDraft {
    type Out = Discarded;

    fn run(self, session: &mut Session) -> Result<Reply<Discarded>, ToolError> {
        session.mail.draft(self.draft)?;
        session.mail.discard_draft(self.draft)?;
        Ok(Reply::new(
            format!("Discarded draft {}.\n", self.draft),
            Discarded { draft: self.draft },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Send {
    /// The draft's id.
    draft: i64,
    /// Send at this RFC 3339 time instead, such as 2026-12-10T09:00:00-08:00.
    at: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Queued {
    /// What cancel_send takes.
    pub outbox_id: i64,
    /// When it goes, RFC 3339 in UTC.
    pub send_at: String,
    pub draft: i64,
}

impl Call for Send {
    type Out = Queued;

    fn run(self, session: &mut Session) -> Result<Reply<Queued>, ToolError> {
        let when = match &self.at {
            Some(at) => When::At {
                at: parse_time(at)?,
            },
            None => When::Now,
        };
        let mail = &session.mail;
        let draft = mail.draft(self.draft)?;
        let outbox_id = mail.send(&draft, when)?;
        let send_at = mail.store().outgoing(outbox_id)?.send_at;
        let to = draft
            .recipients()
            .map(|a| a.email.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let text = format!(
            "Outbox {outbox_id}: “{}” to {to} goes at {}. cancel_send takes it back until then.\n",
            draft.subject,
            utc(send_at)
        );
        Ok(Reply::new(
            text,
            Queued {
                outbox_id,
                send_at: utc(send_at),
                draft: self.draft,
            },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CancelSend {
    /// What send returned, or list_outbox's id.
    outbox_id: i64,
}

impl Call for CancelSend {
    type Out = Drafted;

    fn run(self, session: &mut Session) -> Result<Reply<Drafted>, ToolError> {
        let draft = session.mail.cancel_send(self.outbox_id)?;
        let id = draft
            .id
            .ok_or_else(|| ToolError::new(Code::Internal, "The draft came back without its id."))?;
        let out = Drafted::of(id, draft);
        Ok(Reply::new(
            format!("Took it back; it's draft {id} again.\n\n{}", out.text()),
            out,
        ))
    }
}

#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutStateName {
    Waiting,
    Sending,
    Failed,
}

#[derive(Serialize, JsonSchema)]
pub struct OutboxItem {
    pub id: i64,
    pub account: AccountId,
    pub subject: String,
    pub to: Vec<String>,
    /// RFC 3339, UTC.
    pub send_at: String,
    pub state: OutStateName,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The draft cancel_send reopens.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub draft: Option<i64>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListOutbox {}

#[derive(Serialize, JsonSchema)]
pub struct Outbox {
    pub messages: Vec<OutboxItem>,
}

impl Call for ListOutbox {
    type Out = Outbox;

    fn run(self, session: &mut Session) -> Result<Reply<Outbox>, ToolError> {
        let messages: Vec<OutboxItem> = session
            .mail
            .outbox()?
            .into_iter()
            .map(|out| OutboxItem {
                id: out.id,
                account: out.account,
                subject: out.subject,
                to: out.envelope.to,
                send_at: utc(out.send_at),
                state: match out.state {
                    OutState::Waiting => OutStateName::Waiting,
                    OutState::Sending => OutStateName::Sending,
                    OutState::Failed => OutStateName::Failed,
                },
                error: out.error,
                draft: out.draft,
            })
            .collect();
        let text: String = messages
            .iter()
            .map(|m| {
                let state = match m.state {
                    OutStateName::Waiting => format!("goes at {}", m.send_at),
                    OutStateName::Sending => "sending".into(),
                    OutStateName::Failed => {
                        format!("failed: {}", m.error.as_deref().unwrap_or("unknown"))
                    }
                };
                format!("{} “{}” to {}: {state}\n", m.id, m.subject, m.to.join(", "))
            })
            .collect();
        Ok(Reply::new(
            if text.is_empty() {
                "The outbox is empty.\n".into()
            } else {
                text
            },
            Outbox { messages },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RetrySend {
    outbox_id: i64,
}

#[derive(Serialize, JsonSchema)]
pub struct Retried {
    pub outbox_id: i64,
}

impl Call for RetrySend {
    type Out = Retried;

    fn run(self, session: &mut Session) -> Result<Reply<Retried>, ToolError> {
        session.mail.retry_send(self.outbox_id)?;
        Ok(Reply::new(
            format!("Trying outbox {} again now.\n", self.outbox_id),
            Retried {
                outbox_id: self.outbox_id,
            },
        ))
    }
}
