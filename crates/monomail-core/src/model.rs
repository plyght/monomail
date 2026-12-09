//! What mail is made of, as every backend, the store, the window and the MCP
//! tools see it.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt;

/// An account's id: a short slug the user never sees, stable across renames.
#[derive(
    Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(transparent)]
pub struct AccountId(pub String);

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A message's row in the store.
pub type MessageId = i64;
/// A mailbox's row in the store.
pub type MailboxId = i64;
/// A conversation's row in the store.
pub type ThreadId = i64;

/// What a mailbox is for, whatever the server calls it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Inbox,
    Drafts,
    Sent,
    Archive,
    /// Gmail's All Mail: every message, whatever else it's in.
    All,
    Junk,
    Trash,
    Starred,
    Important,
    /// A folder or label the user made.
    Custom,
}

impl Role {
    pub fn name(self) -> &'static str {
        match self {
            Role::Inbox => "Inbox",
            Role::Drafts => "Drafts",
            Role::Sent => "Sent",
            Role::Archive => "Archive",
            Role::All => "All Mail",
            Role::Junk => "Junk",
            Role::Trash => "Trash",
            Role::Starred => "Starred",
            Role::Important => "Important",
            Role::Custom => "Folder",
        }
    }

    pub fn parse(name: &str) -> Option<Role> {
        Some(match name.to_ascii_lowercase().as_str() {
            "inbox" => Role::Inbox,
            "drafts" | "draft" => Role::Drafts,
            "sent" => Role::Sent,
            "archive" | "archived" => Role::Archive,
            "all" | "all mail" | "allmail" => Role::All,
            "junk" | "spam" => Role::Junk,
            "trash" | "deleted" | "bin" => Role::Trash,
            "starred" | "flagged" => Role::Starred,
            "important" => Role::Important,
            _ => return None,
        })
    }

    /// The order the sidebar lists an account's mailboxes in.
    pub fn rank(self) -> u8 {
        match self {
            Role::Inbox => 0,
            Role::Starred => 1,
            Role::Important => 2,
            Role::Drafts => 3,
            Role::Sent => 4,
            Role::Archive => 5,
            Role::All => 6,
            Role::Junk => 7,
            Role::Trash => 8,
            Role::Custom => 9,
        }
    }
}

impl Mailbox {
    /// What the sidebar calls it: a role's own name, so every account's
    /// INBOX or `[Gmail]/Sent Mail` reads alike, or the name it was given.
    pub fn title(&self) -> &str {
        match self.role {
            Role::Custom => &self.name,
            role => role.name(),
        }
    }
}

/// A mailbox as the store keeps it: an IMAP folder, a JMAP mailbox or a
/// Gmail label.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Mailbox {
    pub id: MailboxId,
    pub account: AccountId,
    /// The server's name for it: an IMAP path, a JMAP or Gmail id.
    pub remote: String,
    /// What the user sees: the path's last part, or the label's name.
    pub name: String,
    /// The full path, `/`-separated, for nesting.
    pub path: String,
    pub role: Role,
    pub unread: u32,
    pub total: u32,
    /// Whether its messages also live elsewhere, as Gmail labels do: moving
    /// out of one removes a label instead of the message.
    pub is_label: bool,
    /// A label's color, as `#rrggbb`.
    pub color: Option<String>,
}

/// Someone a message is from or to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
pub struct Address {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    pub fn new(name: Option<&str>, email: &str) -> Address {
        Address {
            name: name
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(String::from),
            email: email.trim().to_string(),
        }
    }

    /// The name, or the mailbox part of the address without one.
    pub fn display(&self) -> &str {
        match &self.name {
            Some(name) => name,
            None => self.email.split('@').next().unwrap_or(&self.email),
        }
    }

    /// Parses `Name <a@b>, c@d`.
    pub fn parse_list(text: &str) -> Vec<Address> {
        split_addresses(text)
            .into_iter()
            .filter_map(|part| Address::parse(&part))
            .collect()
    }

    pub fn parse(text: &str) -> Option<Address> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        if let (Some(open), Some(close)) = (text.rfind('<'), text.rfind('>'))
            && open < close
        {
            let email = text[open + 1..close].trim();
            let name = text[..open].trim().trim_matches('"').trim();
            return email.contains('@').then(|| Address::new(Some(name), email));
        }
        text.contains('@').then(|| Address::new(None, text))
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.name {
            Some(name) if name.contains([',', '"', '<', '>', '@', ';']) => {
                write!(f, "\"{}\" <{}>", name.replace('"', "'"), self.email)
            }
            Some(name) => write!(f, "{name} <{}>", self.email),
            None => f.write_str(&self.email),
        }
    }
}

/// Splits on commas and semicolons outside quotes and angle brackets.
fn split_addresses(text: &str) -> Vec<String> {
    let (mut parts, mut current) = (Vec::new(), String::new());
    let (mut quoted, mut angled) = (false, false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => angled = true,
            '>' if !quoted => angled = false,
            ',' | ';' if !quoted && !angled => {
                parts.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    parts.push(current);
    parts
}

/// A message's state, as IMAP's system flags and Gmail's labels both say it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Flags {
    pub seen: bool,
    pub flagged: bool,
    pub answered: bool,
    pub forwarded: bool,
    pub draft: bool,
}

/// One message in a list: everything a row shows, without the body.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Summary {
    pub id: MessageId,
    pub account: AccountId,
    pub thread: ThreadId,
    pub mailbox: MailboxId,
    pub from: Address,
    pub to: Vec<Address>,
    pub subject: String,
    pub snippet: String,
    /// Seconds since the epoch.
    pub date: i64,
    pub flags: Flags,
    pub has_attachments: bool,
    /// The labels and mailboxes it's in besides `mailbox`, by name.
    pub labels: Vec<String>,
    /// Messages in its conversation, in this list's view.
    pub thread_count: u32,
    /// When it comes back to the inbox, while it's snoozed.
    pub snoozed_until: Option<i64>,
    /// When it goes out, while it waits in the outbox.
    pub send_at: Option<i64>,
}

/// A file attached to a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub index: usize,
    pub name: String,
    pub mime: String,
    pub size: usize,
    /// The id an HTML part refers to it by, as `cid:`.
    pub content_id: Option<String>,
    /// Shown in the body rather than listed.
    pub inline: bool,
}

/// A message to read.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub summary: Summary,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    /// From the List-Unsubscribe header: a `mailto:` or an `https:` URL.
    pub unsubscribe: Option<Unsubscribe>,
    /// The signature and encryption it arrived with.
    pub security: Security,
    /// An invitation it carries, from a `text/calendar` part.
    pub invite: Option<crate::calendar::Invite>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Security {
    pub encrypted: bool,
    pub signed: bool,
    /// Whether the signature checked out against a key we hold.
    pub verified: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Unsubscribe {
    /// RFC 8058: a POST to this URL unsubscribes with no page to visit.
    OneClick(String),
    Web(String),
    Mail(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_with_quotes_and_commas_inside_names() {
        let list = Address::parse_list(r#""Doe, Jane" <jane@x.org>, bob@y.com; Ann <ann@z.io>"#);
        assert_eq!(
            list,
            vec![
                Address::new(Some("Doe, Jane"), "jane@x.org"),
                Address::new(None, "bob@y.com"),
                Address::new(Some("Ann"), "ann@z.io"),
            ]
        );
        assert_eq!(list[0].to_string(), "\"Doe, Jane\" <jane@x.org>");
        assert_eq!(list[1].display(), "bob");
    }

    #[test]
    fn text_without_an_at_is_not_an_address() {
        assert!(Address::parse_list("hello, world").is_empty());
    }
}
