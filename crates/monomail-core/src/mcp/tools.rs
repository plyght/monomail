//! Every tool: its name, profile, hints and description, and the module
//! whose `Call` decodes its arguments, calls [`crate::service::Mail`] and
//! replies.

mod change;
mod organize;
mod read;
mod write;

use super::contract::{Code, Hints, Profile, Reply, ToolError, input_schema, output_schema};
use super::session::Session;
use schemars::JsonSchema;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// A tool's arguments, which run it.
trait Call: DeserializeOwned + JsonSchema {
    type Out: Serialize + JsonSchema;
    fn run(self, session: &mut Session) -> Result<Reply<Self::Out>, ToolError>;
}

/// A tool agents can call, as `tools/list` describes it.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub profile: Profile,
    pub hints: Hints,
    input: fn() -> Value,
    output: fn() -> Value,
    call: fn(&mut Session, Value) -> Result<Answer, ToolError>,
}

pub(super) struct Answer {
    text: String,
    data: Value,
}

impl Tool {
    pub fn input_schema(&self) -> Value {
        (self.input)()
    }

    pub fn output_schema(&self) -> Value {
        (self.output)()
    }

    pub(super) fn run(&self, session: &mut Session, arguments: Value) -> Result<Answer, ToolError> {
        (self.call)(session, arguments)
    }
}

const fn tool<C: Call>(
    name: &'static str,
    profile: Profile,
    hints: Hints,
    description: &'static str,
) -> Tool {
    Tool {
        name,
        description,
        profile,
        hints,
        input: input_schema::<C>,
        output: output_schema::<C::Out>,
        call: call::<C>,
    }
}

/// Arguments that don't decode are the agent's to fix, so they're a tool
/// error it reads, not a protocol error.
fn call<C: Call>(session: &mut Session, arguments: Value) -> Result<Answer, ToolError> {
    let args: C =
        serde_json::from_value(arguments).map_err(|e| ToolError::invalid(e.to_string()))?;
    let reply = args.run(session)?;
    let data = serde_json::to_value(reply.data)
        .map_err(|e| ToolError::new(Code::Internal, e.to_string()))?;
    Ok(Answer {
        text: reply.text,
        data,
    })
}

/// `tools/list`'s entries for the tools a session `offers`.
pub(super) fn list(offers: impl Fn(&Tool) -> bool) -> Vec<Value> {
    TOOLS
        .iter()
        .filter(|tool| offers(tool))
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema(),
                "outputSchema": tool.output_schema(),
                "annotations": tool.hints.to_json(),
            })
        })
        .collect()
}

/// A `tools/call` result: the terse text, the typed result, and whether it
/// failed.
pub(super) fn answer(answered: Result<Answer, ToolError>) -> Value {
    match answered {
        Ok(answer) => {
            let text = if answer.text.is_empty() {
                "No results.".to_string()
            } else {
                answer.text
            };
            json!({
                "content": [{"type": "text", "text": text}],
                "structuredContent": answer.data,
                "isError": false,
            })
        }
        Err(e) => json!({
            "content": [{"type": "text", "text": e.text()}],
            "structuredContent": {"error": e},
            "isError": true,
        }),
    }
}

use Profile::{All, Core};

pub const TOOLS: [Tool; 26] = [
    // Reading.
    tool::<read::ListAccounts>(
        "list_accounts",
        Core,
        Hints::READ,
        "The user's mail accounts: id, address, aliases, protocol and whether it keeps labels (Gmail, \
        JMAP) or folders (IMAP). Also the unread count of the inboxes and the Undo Send delay.",
    ),
    tool::<read::ListMailboxes>(
        "list_mailboxes",
        Core,
        Hints::READ,
        "Every account's mailboxes, or one account's: id, name, path, role (inbox, sent, archive, \
        trash, junk, custom…), unread and total. Ids go to search_mail's mailbox and act's mailbox.",
    ),
    tool::<read::SearchMail>(
        "search_mail",
        Core,
        Hints::READ,
        "Search and list mail on this computer, newest first. text takes the search field's syntax: \
        words and \"phrases\", from:, to:, subject:, has:attachment, filename:pdf, is:unread, is:read, \
        is:starred, in:sent or in:<mailbox name>, label:, after:2026-01-01 or after:7d, before:, \
        larger:5M, smaller:, account:<id>. view or mailbox narrows it; without either it searches \
        everything but the Trash and Junk. threaded gives one row per conversation, its newest \
        message. Returns message ids for read_message and act.",
    ),
    tool::<read::ReadMessage>(
        "read_message",
        Core,
        Hints::READ.net(),
        "Read one message: headers, plain-text body (HTML converted to text; remote content is never \
        loaded), attachments by index, any calendar invitation, and whether it can be unsubscribed \
        from. Asks the server for the body if it isn't on this computer yet. Doesn't mark it read; \
        act does.",
    ),
    tool::<read::ReadThread>(
        "read_thread",
        Core,
        Hints::READ.net(),
        "Read a whole conversation, oldest first, given any message in it or its thread id: each \
        message's headers and plain-text body, cut to max_chars each.",
    ),
    tool::<read::GetAttachment>(
        "get_attachment",
        Core,
        Hints::ADD.net(),
        "Save a message's attachment, by the index read_message lists, into a folder (absolute or \
        ~/…). Never overwrites: a taken name gets a number. Returns the file's path.",
    ),
    tool::<read::Contacts>(
        "contacts",
        Core,
        Hints::READ,
        "People the user has written to or heard from whose name or address starts with prefix, \
        most written to first. An empty prefix lists the most frequent.",
    ),
    // Changing mail.
    tool::<change::Act>(
        "act",
        Core,
        Hints::ADD,
        "Do what the window's buttons do to messages: mark_read, mark_unread, star, unstar, archive, \
        move_to_inbox, trash, junk, not_junk, move (to mailbox), label or unlabel (mailbox), snooze \
        (until a time), unsnooze, mute, unmute. Most act on each message's whole conversation, as \
        the window does; label and unlabel on the messages given. Shows here at once and reaches \
        the server soon after. Returns an undo_id for undo. Deleting for good is delete_messages.",
    ),
    tool::<change::DeleteMessages>(
        "delete_messages",
        Core,
        Hints::CHANGE,
        "Delete messages for good, here and on the server. Only messages in the Trash or Junk; \
        trash others with act first. Can't be undone.",
    ),
    tool::<change::Undo>(
        "undo",
        Core,
        Hints::ADD,
        "Undo something act did in this session, by the undo_id it returned, or the latest without \
        one. Each undo_id works once.",
    ),
    tool::<change::Rsvp>(
        "rsvp",
        Core,
        Hints::ADD.net(),
        "Answer the calendar invitation a message carries (read_message shows it): accept, \
        tentative or decline. Sends the organizer a reply at once.",
    ),
    tool::<change::Unsubscribe>(
        "unsubscribe",
        Core,
        Hints::ADD.net(),
        "Leave the mailing list a message came from, as its List-Unsubscribe header says: by \
        one-click, or by sending the list a message. When the list only offers a web page, returns \
        its URL for the user to visit; it's not visited.",
    ),
    tool::<change::SyncNow>(
        "sync_now",
        Core,
        Hints::ADD.net().idempotent(),
        "Ask every account, or one, to sync with its server now: fetch new mail and send queued \
        changes. Returns at once; the sync runs in the background.",
    ),
    // Writing.
    tool::<write::ComposeDraft>(
        "compose_draft",
        Core,
        Hints::ADD.net(),
        "Start a message and save it as a draft: new (from account, or the first), or a reply, \
        reply_all or forward of message, with recipients, Re:/Fwd: subject, quoted text and \
        forwarded attachments filled in as the window does. from picks one of the account's \
        addresses; to, cc, bcc and subject given replace those; body is what you write, placed above the signature and any quoted text. attach adds \
        files by path. Returns the draft and its id for update_draft and send. Nothing is sent.",
    ),
    tool::<write::UpdateDraft>(
        "update_draft",
        Core,
        Hints::CHANGE.idempotent(),
        "Change a saved draft. to, cc, bcc and subject replace those; body replaces the whole body, \
        signature and quoted text included; attach adds files by path; remove_attachments drops \
        attachments by name. Returns the draft.",
    ),
    tool::<write::ListDrafts>(
        "list_drafts",
        Core,
        Hints::READ,
        "The drafts saved on this computer, with ids for update_draft, send and discard_draft.",
    ),
    tool::<write::DiscardDraft>(
        "discard_draft",
        Core,
        Hints::CHANGE,
        "Delete a saved draft. Can't be undone.",
    ),
    tool::<write::Send>(
        "send",
        Core,
        Hints::ADD.net(),
        "Send a saved draft. It waits in the outbox for the user's Undo Send delay (list_accounts \
        says how long), or until at, an RFC 3339 time, to schedule it; cancel_send takes it back \
        until then. Refuses a draft with no valid recipient. Returns the outbox id.",
    ),
    tool::<write::CancelSend>(
        "cancel_send",
        Core,
        Hints::ADD,
        "Take a message back out of the outbox before it goes, by outbox id, and return its draft \
        to edit or send again. Refuses one already sending.",
    ),
    tool::<write::ListOutbox>(
        "list_outbox",
        Core,
        Hints::READ,
        "Messages waiting to go, going, or that failed: outbox id, subject, recipients, when it goes \
        and any error.",
    ),
    tool::<write::RetrySend>(
        "retry_send",
        All,
        Hints::ADD.net(),
        "Try a failed message in the outbox again now, by outbox id.",
    ),
    // Organizing.
    tool::<organize::CreateMailbox>(
        "create_mailbox",
        All,
        Hints::ADD.net(),
        "Create a folder, or a label on Gmail and JMAP, in an account. A / in name nests it. It \
        appears in list_mailboxes once the server has made it.",
    ),
    tool::<organize::RenameMailbox>(
        "rename_mailbox",
        All,
        Hints::CHANGE.net(),
        "Rename a folder or label the user made, by mailbox id. The inbox, sent and other special \
        mailboxes can't be renamed.",
    ),
    tool::<organize::DeleteMailbox>(
        "delete_mailbox",
        All,
        Hints::CHANGE.net(),
        "Delete a folder or label the user made, by mailbox id. On most IMAP servers the mail only \
        it holds goes with it. Can't be undone.",
    ),
    tool::<organize::ListRules>(
        "list_rules",
        All,
        Hints::READ,
        "The rules that sort new mail as it arrives, in order, as save_rules takes them.",
    ),
    tool::<organize::SaveRules>(
        "save_rules",
        All,
        Hints::CHANGE.idempotent(),
        "Replace every rule with rules, in order; list_rules first to keep the others. A rule has a \
        name, conditions on from, to, subject, body or list (contains, is, starts_with, ends_with), \
        all or any of them, an optional account, and then-steps: mark_read, star, archive, trash, \
        junk, move_to a mailbox name, label. Applies to mail that arrives from now on.",
    ),
];
