//! What the user does to messages. Each action changes the store at once, so
//! the window answers before the server does, and queues what the server must
//! do. Each returns its undo: the actions that put things back.

use crate::accounts::{Account, Protocol};
use crate::model::{MailboxId, MessageId, Role};
use crate::store::{FlagChange, Op, Store};
use crate::{Error, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    Read {
        read: bool,
    },
    Star {
        starred: bool,
    },
    /// Out of the inbox, into the Archive (or, for labels, just out).
    Archive,
    /// Back to the inbox.
    Unarchive,
    Trash,
    /// Spam, or not spam, which goes back to the inbox.
    Junk {
        junk: bool,
    },
    Move {
        /// Where it's moving from; its first mailbox if none.
        #[serde(default)]
        from: Option<MailboxId>,
        to: MailboxId,
    },
    Label {
        mailbox: MailboxId,
        add: bool,
    },
    /// Gone for good. Only from the Trash or Junk.
    Delete,
    /// Out of the inbox until then; none wakes it now.
    Snooze {
        until: Option<i64>,
    },
    /// New replies skip the inbox.
    Mute {
        muted: bool,
    },
}

impl Action {
    /// The words for a toast: "Archived 3 conversations".
    pub fn past(&self) -> &'static str {
        match self {
            Action::Read { read: true } => "Marked as read",
            Action::Read { read: false } => "Marked as unread",
            Action::Star { starred: true } => "Starred",
            Action::Star { starred: false } => "Unstarred",
            Action::Archive => "Archived",
            Action::Unarchive => "Moved to Inbox",
            Action::Trash => "Moved to Trash",
            Action::Junk { junk: true } => "Marked as junk",
            Action::Junk { junk: false } => "Marked as not junk",
            Action::Move { .. } => "Moved",
            Action::Label { add: true, .. } => "Labeled",
            Action::Label { add: false, .. } => "Label removed",
            Action::Delete => "Deleted",
            Action::Snooze { until: Some(_) } => "Snoozed",
            Action::Snooze { until: None } => "Unsnoozed",
            Action::Mute { muted: true } => "Muted",
            Action::Mute { muted: false } => "Unmuted",
        }
    }

    /// Whether it acts on the whole conversation, as Archive does, or only on
    /// the messages picked.
    pub fn whole_thread(&self) -> bool {
        !matches!(self, Action::Label { .. } | Action::Delete)
    }
}

/// What puts an action back: further actions, message by message.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Undo {
    pub steps: Vec<(MessageId, Action)>,
}

impl Undo {
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

/// Whether a message can be in several mailboxes at once on this account.
pub fn uses_labels(account: &Account) -> bool {
    !matches!(account.protocol, Protocol::Imap { .. })
}

fn target(store: &Store, account: &Account, role: Role) -> Result<MailboxId> {
    store
        .mailbox_with_role(&account.id, role)?
        .map(|m| m.id)
        .ok_or_else(|| {
            Error::not_found(format!("{} has no {} mailbox.", account.label, role.name()))
        })
}

fn roles_of(store: &Store, message: MessageId) -> Result<Vec<(MailboxId, Role)>> {
    store
        .memberships(message)?
        .into_iter()
        .map(|(id, _)| Ok((id, store.mailbox(id)?.role)))
        .collect()
}

/// Moves one message between mailboxes here and queues it for the server.
fn shift(
    store: &Store,
    account: &Account,
    message: MessageId,
    from: MailboxId,
    to: MailboxId,
) -> Result<(MessageId, Action)> {
    if from == to {
        return Ok((message, Action::Move { from: Some(to), to }));
    }
    // Into the new one first: a message in no mailbox is gone.
    store.add_to(message, to, None)?;
    store.remove_from(message, from)?;
    store.enqueue(&account.id, &Op::Move { message, from, to })?;
    Ok((
        message,
        Action::Move {
            from: Some(to),
            to: from,
        },
    ))
}

/// Does `action` to `message`, returning its undo steps.
pub fn apply(
    store: &Store,
    account: &Account,
    message: MessageId,
    action: &Action,
) -> Result<Vec<(MessageId, Action)>> {
    let flags = |set: FlagChange| -> Result<()> {
        store.change_flags(message, set)?;
        store.enqueue(&account.id, &Op::Flags { message, set })?;
        Ok(())
    };
    let boxes = roles_of(store, message)?;
    let first = |roles: &[Role]| {
        boxes
            .iter()
            .find(|(_, r)| roles.contains(r))
            .map(|(id, _)| *id)
    };
    // What a message is in, other than the All Mail that holds everything.
    let home = boxes
        .iter()
        .find(|(_, r)| *r != Role::All)
        .map(|(id, _)| *id);
    Ok(match action {
        Action::Read { read } => {
            let was = store.flags(message)?.seen;
            if was == *read {
                return Ok(Vec::new());
            }
            flags(FlagChange {
                seen: Some(*read),
                ..FlagChange::default()
            })?;
            vec![(message, Action::Read { read: was })]
        }
        Action::Star { starred } => {
            let was = store.flags(message)?.flagged;
            if was == *starred {
                return Ok(Vec::new());
            }
            flags(FlagChange {
                flagged: Some(*starred),
                ..FlagChange::default()
            })?;
            vec![(message, Action::Star { starred: was })]
        }
        Action::Archive => {
            let Some(inbox) = first(&[Role::Inbox]) else {
                return Ok(Vec::new());
            };
            let to = store
                .mailbox_with_role(&account.id, Role::Archive)?
                .or(store.mailbox_with_role(&account.id, Role::All)?)
                .map(|m| m.id);
            match to {
                // With labels, All Mail already holds it: leaving the inbox is enough.
                Some(to) if uses_labels(account) && boxes.iter().any(|(id, _)| *id == to) => {
                    store.remove_from(message, inbox)?;
                    store.enqueue(
                        &account.id,
                        &Op::Move {
                            message,
                            from: inbox,
                            to,
                        },
                    )?;
                    vec![(message, Action::Unarchive)]
                }
                Some(to) => vec![shift(store, account, message, inbox, to)?],
                None => {
                    return Err(Error::invalid(format!(
                        "{} has no Archive folder.",
                        account.label
                    )));
                }
            }
        }
        Action::Unarchive => {
            if first(&[Role::Inbox]).is_some() {
                return Ok(Vec::new());
            }
            let inbox = target(store, account, Role::Inbox)?;
            let from = first(&[Role::Archive, Role::All]).or(home);
            match from {
                Some(from)
                    if uses_labels(account) && boxes.iter().any(|(_, r)| *r == Role::All) =>
                {
                    store.add_to(message, inbox, None)?;
                    store.enqueue(
                        &account.id,
                        &Op::Move {
                            message,
                            from,
                            to: inbox,
                        },
                    )?;
                    vec![(message, Action::Archive)]
                }
                Some(from) => vec![shift(store, account, message, from, inbox)?],
                None => Vec::new(),
            }
        }
        Action::Trash | Action::Junk { junk: true } => {
            let role = if matches!(action, Action::Trash) {
                Role::Trash
            } else {
                Role::Junk
            };
            if first(&[role]).is_some() {
                return Ok(Vec::new());
            }
            let to = target(store, account, role)?;
            let from = first(&[Role::Inbox])
                .or(home)
                .ok_or_else(|| Error::not_found("That message is in no mailbox."))?;
            let undo = shift(store, account, message, from, to)?;
            // It leaves its labels too, but All Mail no longer shows it.
            for (other, role) in &boxes {
                if *other != from && *role != Role::All {
                    store.remove_from(message, *other)?;
                }
            }
            if role == Role::Junk {
                store.trust_sender(&store.summary_of(message)?.from.email, false)?;
            }
            vec![undo]
        }
        Action::Junk { junk: false } => {
            let Some(junk) = first(&[Role::Junk]) else {
                return Ok(Vec::new());
            };
            vec![shift(
                store,
                account,
                message,
                junk,
                target(store, account, Role::Inbox)?,
            )?]
        }
        Action::Move { from, to } => {
            let from = from
                .filter(|f| boxes.iter().any(|(id, _)| id == f))
                .or(home)
                .ok_or_else(|| Error::not_found("That message is in no mailbox."))?;
            if store.mailbox(*to)?.account != account.id {
                return Err(Error::invalid(
                    "Messages move only between one account's mailboxes.",
                ));
            }
            vec![shift(store, account, message, from, *to)?]
        }
        Action::Label { mailbox, add } => {
            let has = boxes.iter().any(|(id, _)| id == mailbox);
            if has == *add {
                return Ok(Vec::new());
            }
            if *add {
                if uses_labels(account) {
                    store.add_to(message, *mailbox, None)?;
                }
            } else {
                if boxes.len() == 1 {
                    return Err(Error::invalid(
                        "A message has to stay in one mailbox. Move it instead.",
                    ));
                }
                store.remove_from(message, *mailbox)?;
            }
            store.enqueue(
                &account.id,
                &Op::Label {
                    message,
                    mailbox: *mailbox,
                    add: *add,
                },
            )?;
            vec![(
                message,
                Action::Label {
                    mailbox: *mailbox,
                    add: !add,
                },
            )]
        }
        Action::Delete => {
            if !boxes
                .iter()
                .any(|(_, r)| matches!(r, Role::Trash | Role::Junk))
            {
                return Err(Error::invalid(
                    "Only messages in the Trash or Junk can be deleted for good.",
                ));
            }
            store.enqueue(&account.id, &Op::Destroy { message })?;
            store.forget(message)?;
            Vec::new()
        }
        Action::Snooze { until } => {
            let was = store.summary_of(message)?.snoozed_until;
            store.snooze(message, *until)?;
            if until.is_some() && !store.flags(message)?.seen {
                flags(FlagChange {
                    seen: Some(true),
                    ..FlagChange::default()
                })?;
            }
            vec![(message, Action::Snooze { until: was })]
        }
        Action::Mute { muted } => {
            let thread = store.thread_of(message)?;
            store.set_muted(thread, *muted)?;
            let mut undo = vec![(message, Action::Mute { muted: !muted })];
            if *muted {
                undo.extend(apply(store, account, message, &Action::Archive)?);
            }
            undo
        }
    })
}

/// Does `action` to each message, as one step to undo.
pub fn apply_all(
    store: &Store,
    accounts: &[Account],
    messages: &[MessageId],
    action: &Action,
) -> Result<Undo> {
    let mut ids: Vec<MessageId> = Vec::new();
    for &id in messages {
        if action.whole_thread() {
            for m in store.thread(store.thread_of(id)?)? {
                if !ids.contains(&m.id) {
                    ids.push(m.id);
                }
            }
        } else if !ids.contains(&id) {
            ids.push(id);
        }
    }
    // Muting is the conversation's, not each message's.
    if matches!(action, Action::Mute { .. }) {
        ids.dedup_by_key(|id| store.thread_of(*id).unwrap_or(*id));
    }
    store.batch(|store| {
        let mut undo = Undo::default();
        for id in ids {
            let (account, _) = store.remote(id)?;
            let account = accounts
                .iter()
                .find(|a| a.id == account)
                .ok_or_else(|| Error::not_found(format!("No account {account}.")))?;
            // A conversation's messages can be in several places; one that
            // isn't where the action applies is skipped, not an error.
            match apply(store, account, id, action) {
                Ok(steps) => undo.steps.extend(steps),
                Err(e) if e.code == crate::ErrorCode::NotFound && action.whole_thread() => {}
                Err(e) => return Err(e),
            }
        }
        Ok(undo)
    })
}

/// Puts back what an action did.
pub fn undo(store: &Store, accounts: &[Account], undo: &Undo) -> Result<()> {
    store.batch(|store| {
        for (id, action) in undo.steps.iter().rev() {
            let (account, _) = store.remote(*id)?;
            if let Some(account) = accounts.iter().find(|a| a.id == account) {
                apply(store, account, *id, action)?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Auth, Preset};
    use crate::model::AccountId;
    use crate::store::tests::{boxes, incoming, raw};
    use crate::store::{List, RemoteMailbox, View};

    fn account(protocol: Protocol) -> Account {
        Account {
            id: AccountId("a".into()),
            label: "A".into(),
            name: "A".into(),
            email: "me@example.org".into(),
            aliases: vec![],
            protocol,
            auth: Auth::Password,
            color: None,
            signature: None,
            keep_days: None,
        }
    }

    fn imap() -> Account {
        account(Preset::Yahoo.settings("me@yahoo.com").unwrap().0)
    }

    fn with_archive() -> Vec<RemoteMailbox> {
        let mut b = boxes();
        b.push(RemoteMailbox {
            remote: "Archive".into(),
            name: "Archive".into(),
            path: "Archive".into(),
            role: Role::Archive,
            is_label: false,
            color: None,
        });
        b
    }

    fn inbox_list() -> List {
        List {
            view: Some(View::Role { role: Role::Inbox }),
            threaded: true,
            ..List::default()
        }
    }

    #[test]
    fn archive_moves_the_whole_conversation_and_undo_brings_it_back() {
        let store = Store::memory().unwrap();
        let account = imap();
        let inbox = store.set_mailboxes(&account.id, &with_archive()).unwrap()[0].id;
        let first = store
            .upsert(
                &account.id,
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
            .upsert(
                &account.id,
                &incoming(
                    "2",
                    raw(
                        "m2@x",
                        "Re: Plan",
                        "b@x.org",
                        "Mon, 1 Dec 2026 11:00:00 +0000",
                        Some("m1@x"),
                        "r",
                    ),
                    inbox,
                ),
            )
            .unwrap();
        let accounts = [account.clone()];
        let undo = apply_all(&store, &accounts, &[first], &Action::Archive).unwrap();
        assert!(store.list(&inbox_list()).unwrap().is_empty());
        assert_eq!(undo.steps.len(), 2);
        assert_eq!(store.pending(&account.id).unwrap().len(), 2);
        let archive = store
            .mailbox_with_role(&account.id, Role::Archive)
            .unwrap()
            .unwrap();
        assert_eq!(store.mailbox(archive.id).unwrap().total, 2);
        super::undo(&store, &accounts, &undo).unwrap();
        assert_eq!(store.list(&inbox_list()).unwrap().len(), 1);
        assert_eq!(store.pending(&account.id).unwrap().len(), 4);
    }

    #[test]
    fn labels_add_and_remove_without_moving_and_never_strand_a_message() {
        let store = Store::memory().unwrap();
        let account = account(Protocol::Gmail);
        let boxes = store.set_mailboxes(&account.id, &boxes()).unwrap();
        let (inbox, receipts) = (
            boxes[0].id,
            boxes.iter().find(|b| b.name == "Receipts").unwrap().id,
        );
        let id = store
            .upsert(
                &account.id,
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
        let accounts = [account];
        apply_all(
            &store,
            &accounts,
            &[id],
            &Action::Label {
                mailbox: receipts,
                add: true,
            },
        )
        .unwrap();
        assert_eq!(store.memberships(id).unwrap().len(), 2);
        assert_eq!(store.list(&inbox_list()).unwrap()[0].labels, ["Receipts"]);
        apply_all(
            &store,
            &accounts,
            &[id],
            &Action::Label {
                mailbox: receipts,
                add: false,
            },
        )
        .unwrap();
        assert!(
            apply_all(
                &store,
                &accounts,
                &[id],
                &Action::Label {
                    mailbox: inbox,
                    add: false
                }
            )
            .is_err()
        );
    }

    #[test]
    fn delete_is_only_from_the_trash() {
        let store = Store::memory().unwrap();
        let account = imap();
        let inbox = store.set_mailboxes(&account.id, &boxes()).unwrap()[0].id;
        let id = store
            .upsert(
                &account.id,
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
        let accounts = [account];
        assert!(apply_all(&store, &accounts, &[id], &Action::Delete).is_err());
        apply_all(&store, &accounts, &[id], &Action::Trash).unwrap();
        apply_all(&store, &accounts, &[id], &Action::Delete).unwrap();
        assert!(store.summary_of(id).is_err());
    }

    #[test]
    fn read_and_star_undo_to_what_they_were() {
        let store = Store::memory().unwrap();
        let account = imap();
        let inbox = store.set_mailboxes(&account.id, &boxes()).unwrap()[0].id;
        let id = store
            .upsert(
                &account.id,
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
        let accounts = [account];
        let undo = apply_all(&store, &accounts, &[id], &Action::Read { read: true }).unwrap();
        assert!(store.flags(id).unwrap().seen);
        super::undo(&store, &accounts, &undo).unwrap();
        assert!(!store.flags(id).unwrap().seen);
        // Doing what's already so queues nothing.
        let before = store.pending(&accounts[0].id).unwrap().len();
        apply_all(&store, &accounts, &[id], &Action::Read { read: false }).unwrap();
        assert_eq!(store.pending(&accounts[0].id).unwrap().len(), before);
    }
}
