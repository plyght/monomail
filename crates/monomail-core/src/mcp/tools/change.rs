//! Changing mail: act, delete_messages, undo, rsvp, unsubscribe and
//! sync_now.

use super::Call;
use crate::actions::Action;
use crate::calendar::Answer;
use crate::mcp::contract::{Reply, ToolError, parse_time};
use crate::mcp::session::Session;
use crate::model::{AccountId, Address, MailboxId, MessageId};
use crate::unsubscribe::How;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What act does, as the window's buttons name it.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    MarkRead,
    MarkUnread,
    Star,
    Unstar,
    /// Out of the inbox, into the Archive (or, with labels, just out).
    Archive,
    /// Back to the inbox.
    MoveToInbox,
    Trash,
    /// Into Junk; the sender's remote content is no longer trusted.
    Junk,
    /// Out of Junk, back to the inbox.
    NotJunk,
    /// Into mailbox, out of the one it's in.
    Move,
    /// Add the label mailbox. On IMAP it files a copy there.
    Label,
    /// Take the label mailbox off. A message keeps at least one mailbox.
    Unlabel,
    /// Out of the inbox until until.
    Snooze,
    Unsnooze,
    /// New replies to the conversation skip the inbox; archives it.
    Mute,
    Unmute,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Act {
    /// Message ids from search_mail.
    messages: Vec<MessageId>,
    action: Verb,
    /// For move, label and unlabel: a mailbox id from list_mailboxes.
    mailbox: Option<MailboxId>,
    /// For snooze: when it comes back, as an RFC 3339 time.
    until: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Acted {
    /// What happened, as the window's toast says it.
    pub done: String,
    /// Messages that changed; already-so ones don't count.
    pub changed: usize,
    /// For undo; none when nothing changed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub undo_id: Option<String>,
}

impl Act {
    fn action(&self) -> Result<Action, ToolError> {
        let mailbox = || {
            self.mailbox
                .ok_or_else(|| ToolError::invalid("move, label and unlabel need mailbox."))
        };
        Ok(match self.action {
            Verb::MarkRead => Action::Read { read: true },
            Verb::MarkUnread => Action::Read { read: false },
            Verb::Star => Action::Star { starred: true },
            Verb::Unstar => Action::Star { starred: false },
            Verb::Archive => Action::Archive,
            Verb::MoveToInbox => Action::Unarchive,
            Verb::Trash => Action::Trash,
            Verb::Junk => Action::Junk { junk: true },
            Verb::NotJunk => Action::Junk { junk: false },
            Verb::Move => Action::Move {
                from: None,
                to: mailbox()?,
            },
            Verb::Label => Action::Label {
                mailbox: mailbox()?,
                add: true,
            },
            Verb::Unlabel => Action::Label {
                mailbox: mailbox()?,
                add: false,
            },
            Verb::Snooze => {
                let until = self
                    .until
                    .as_deref()
                    .ok_or_else(|| ToolError::invalid("snooze needs until."))?;
                let until = parse_time(until)?;
                if until <= crate::now() {
                    return Err(ToolError::invalid("until has to be in the future."));
                }
                Action::Snooze { until: Some(until) }
            }
            Verb::Unsnooze => Action::Snooze { until: None },
            Verb::Mute => Action::Mute { muted: true },
            Verb::Unmute => Action::Mute { muted: false },
        })
    }
}

impl Call for Act {
    type Out = Acted;

    fn run(self, session: &mut Session) -> Result<Reply<Acted>, ToolError> {
        if self.messages.is_empty() {
            return Err(ToolError::invalid("Give at least one message."));
        }
        let action = self.action()?;
        let undo = session.mail.act(&self.messages, &action)?;
        let changed = {
            let mut ids: Vec<MessageId> = undo.steps.iter().map(|(id, _)| *id).collect();
            ids.sort_unstable();
            ids.dedup();
            ids.len()
        };
        let done = format!("{} {}", action.past(), messages(changed));
        if undo.is_empty() {
            let text = "Nothing changed: they already were.\n".to_string();
            return Ok(Reply::new(
                text,
                Acted {
                    done: "Nothing changed".into(),
                    changed: 0,
                    undo_id: None,
                },
            ));
        }
        let undo_id = session.keep(done.clone(), undo);
        Ok(Reply::new(
            format!("{done}. undo_id: {undo_id}\n"),
            Acted {
                done,
                changed,
                undo_id: Some(undo_id),
            },
        ))
    }
}

fn messages(n: usize) -> String {
    if n == 1 {
        "1 message".into()
    } else {
        format!("{n} messages")
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteMessages {
    /// Message ids, each in the Trash or Junk.
    messages: Vec<MessageId>,
}

#[derive(Serialize, JsonSchema)]
pub struct Deleted {
    pub deleted: usize,
}

impl Call for DeleteMessages {
    type Out = Deleted;

    fn run(self, session: &mut Session) -> Result<Reply<Deleted>, ToolError> {
        if self.messages.is_empty() {
            return Err(ToolError::invalid("Give at least one message."));
        }
        session.mail.act(&self.messages, &Action::Delete)?;
        let deleted = self.messages.len();
        Ok(Reply::new(
            format!("Deleted {} for good.\n", messages(deleted)),
            Deleted { deleted },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Undo {
    /// What act returned; the latest if none.
    undo_id: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Undone {
    pub undo_id: String,
    /// What was undone: "Archived 2 messages".
    pub undone: String,
}

impl Call for Undo {
    type Out = Undone;

    fn run(self, session: &mut Session) -> Result<Reply<Undone>, ToolError> {
        let (id, what, undo) = session.take(self.undo_id.as_deref())?;
        if let Err(e) = session.mail.undo(&undo) {
            session.restore(id, what, undo);
            return Err(e.into());
        }
        Ok(Reply::new(
            format!("Undid: {what}.\n"),
            Undone {
                undo_id: id,
                undone: what,
            },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Rsvp {
    /// The message carrying the invitation.
    message: MessageId,
    answer: Answer,
}

#[derive(Serialize, JsonSchema)]
pub struct Answered {
    pub answer: Answer,
}

impl Call for Rsvp {
    type Out = Answered;

    fn run(self, session: &mut Session) -> Result<Reply<Answered>, ToolError> {
        session.mail.rsvp(self.message, self.answer)?;
        Ok(Reply::new(
            format!(
                "{} the invitation; the reply is in the outbox.\n",
                self.answer.verb()
            ),
            Answered {
                answer: self.answer,
            },
        ))
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Unsubscribe {
    /// A message from the list.
    message: MessageId,
}

/// How the list was left.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum HowLeft {
    /// The list took a one-click request: done.
    Done,
    /// A message went to the list asking to leave.
    Mailed,
    /// Only a web page does it; the user has to visit url.
    Visit,
}

#[derive(Serialize, JsonSchema)]
pub struct Left {
    pub how: HowLeft,
    /// Where the message went, for mailed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<Address>,
    /// The page to visit, for visit.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Call for Unsubscribe {
    type Out = Left;

    fn run(self, session: &mut Session) -> Result<Reply<Left>, ToolError> {
        let left = |how, to, url| Left { how, to, url };
        Ok(match session.mail.unsubscribe(self.message)? {
            How::Done => Reply::new("Unsubscribed.\n", left(HowLeft::Done, None, None)),
            How::Mail { to, .. } => Reply::new(
                format!("Asked {to} to unsubscribe the user, by mail.\n"),
                left(HowLeft::Mailed, Some(to), None),
            ),
            How::Visit(url) => Reply::new(
                format!(
                    "The list only unsubscribes on its page; the user has to visit it:\n{url}\n"
                ),
                left(HowLeft::Visit, None, Some(url)),
            ),
        })
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SyncNow {
    /// Only this account; every account if none.
    account: Option<AccountId>,
}

#[derive(Serialize, JsonSchema)]
pub struct Syncing {
    pub accounts: Vec<AccountId>,
}

impl Call for SyncNow {
    type Out = Syncing;

    fn run(self, session: &mut Session) -> Result<Reply<Syncing>, ToolError> {
        let accounts = match &self.account {
            Some(id) => vec![session.mail.account(id)?.id],
            None => session.mail.accounts().into_iter().map(|a| a.id).collect(),
        };
        session.mail.sync_now(self.account.as_ref());
        Ok(Reply::new(
            format!(
                "Asked {} to sync; it runs in the background.\n",
                if accounts.len() == 1 {
                    "1 account".to_string()
                } else {
                    format!("{} accounts", accounts.len())
                }
            ),
            Syncing { accounts },
        ))
    }
}
