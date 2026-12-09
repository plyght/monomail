//! Writing mail: drafts, replies and forwards, and the MIME message they
//! become.

use crate::accounts::Account;
use crate::calendar::{self, Answer, Invite};
use crate::model::{AccountId, Address, Message, MessageId};
use crate::store::Envelope;
use crate::{Error, Result};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address as MimeAddress;
use mail_builder::headers::content_type::ContentType;
use mail_builder::mime::{BodyPart, MimePart};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    New,
    Reply,
    ReplyAll,
    Forward,
}

/// Where an attachment's bytes come from when the message is built.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum Source {
    File {
        path: PathBuf,
    },
    /// An attachment of a stored message, as a forward carries it.
    Message {
        message: MessageId,
        index: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct AttachmentDraft {
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub source: Source,
}

/// A message being written. The body is plain text; the HTML alternative is
/// made from it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Draft {
    /// Its row in the store's drafts, once saved.
    #[serde(default)]
    pub id: Option<i64>,
    pub account: AccountId,
    pub from: Address,
    #[serde(default)]
    pub to: Vec<Address>,
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default)]
    pub bcc: Vec<Address>,
    #[serde(default)]
    pub subject: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentDraft>,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    /// The message replied to or forwarded, to mark it answered or forwarded.
    #[serde(default)]
    pub original: Option<MessageId>,
    #[serde(default)]
    pub sign: bool,
    #[serde(default)]
    pub encrypt: bool,
}

impl Draft {
    pub fn new(account: &Account) -> Draft {
        let mut draft = Draft {
            account: account.id.clone(),
            from: account.address(),
            ..Draft::default()
        };
        draft.body = signature_block(account);
        draft
    }

    pub fn recipients(&self) -> impl Iterator<Item = &Address> {
        self.to.iter().chain(&self.cc).chain(&self.bcc)
    }

    /// What stops it going out, in a sentence.
    pub fn problem(&self) -> Option<String> {
        if self.recipients().next().is_none() {
            return Some("Add someone to send it to.".into());
        }
        if let Some(bad) = self.recipients().find(|a| !valid_email(&a.email)) {
            return Some(format!("“{}” isn't an email address.", bad.email));
        }
        None
    }

    /// Whether the body mentions an attachment that isn't there, as Gmail
    /// asks before sending.
    pub fn forgot_attachment(&self) -> bool {
        if !self.attachments.is_empty() {
            return false;
        }
        let own: String = self
            .body
            .lines()
            .take_while(|l| !l.starts_with('>') && !l.starts_with("On ") && *l != "-- ")
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        [
            "attached",
            "attachment",
            "i've attached",
            "see attached",
            "enclosed",
        ]
        .iter()
        .any(|w| own.contains(w))
    }
}

pub fn valid_email(email: &str) -> bool {
    let Some((local, domain)) = email.rsplit_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !email.contains(char::is_whitespace)
}

fn signature_block(account: &Account) -> String {
    match account.signature.as_deref().map(str::trim) {
        Some(signature) if !signature.is_empty() => format!("\n\n-- \n{signature}"),
        _ => String::new(),
    }
}

fn prefixed(prefix: &str, subject: &str) -> String {
    let lower = subject.to_lowercase();
    let has = match prefix {
        "Re:" => lower.starts_with("re:") || lower.starts_with("aw:"),
        _ => lower.starts_with("fwd:") || lower.starts_with("fw:"),
    };
    if has {
        subject.to_string()
    } else {
        format!("{prefix} {subject}")
    }
}

fn date_line(date: i64) -> String {
    chrono::DateTime::from_timestamp(date, 0)
        .map(|d| {
            d.with_timezone(&chrono::Local)
                .format("%a, %b %-d, %Y at %-I:%M %p")
                .to_string()
        })
        .unwrap_or_default()
}

fn quoted(message: &Message) -> String {
    let text = message
        .text
        .clone()
        .or_else(|| message.html.as_deref().map(crate::html::to_text))
        .unwrap_or_default();
    text.lines()
        .map(|l| {
            if l.is_empty() {
                ">".to_string()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A reply to `message`, to its sender or, with `all`, to everyone on it but
/// the user.
pub fn reply(account: &Account, message: &Message, all: bool) -> Draft {
    let s = &message.summary;
    let from_me = account.owns(&s.from.email);
    let mut to: Vec<Address> = if from_me {
        // Replying to one's own message goes to whom it went to.
        s.to.clone()
    } else if !message.reply_to.is_empty() {
        message.reply_to.clone()
    } else {
        vec![s.from.clone()]
    };
    let mut cc = Vec::new();
    if all {
        for person in s.to.iter().chain(&message.cc) {
            if !account.owns(&person.email)
                && !to
                    .iter()
                    .chain(&cc)
                    .any(|a: &Address| a.email.eq_ignore_ascii_case(&person.email))
            {
                cc.push(person.clone());
            }
        }
    }
    to.dedup_by(|a, b| a.email.eq_ignore_ascii_case(&b.email));
    // The identity it was sent to answers it.
    let from =
        s.to.iter()
            .chain(&message.cc)
            .find_map(|a| {
                account
                    .identities()
                    .into_iter()
                    .find(|i| i.email.eq_ignore_ascii_case(&a.email))
            })
            .unwrap_or_else(|| account.address());
    let mut references = message.references.clone();
    references.extend(message.message_id.clone());
    Draft {
        id: None,
        account: account.id.clone(),
        from,
        to,
        cc,
        bcc: Vec::new(),
        subject: prefixed("Re:", &s.subject),
        body: format!(
            "{}\n\nOn {}, {} wrote:\n{}",
            signature_block(account),
            date_line(s.date),
            s.from.display(),
            quoted(message)
        ),
        attachments: Vec::new(),
        kind: if all { Kind::ReplyAll } else { Kind::Reply },
        in_reply_to: message.message_id.clone(),
        references,
        original: Some(s.id),
        sign: false,
        encrypt: false,
    }
}

/// `message` forwarded, with its attachments.
pub fn forward(account: &Account, message: &Message) -> Draft {
    let s = &message.summary;
    let list = |people: &[Address]| {
        people
            .iter()
            .map(Address::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut header = format!(
        "---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {}\nTo: {}\n",
        s.from,
        date_line(s.date),
        s.subject,
        list(&s.to)
    );
    if !message.cc.is_empty() {
        header.push_str(&format!("Cc: {}\n", list(&message.cc)));
    }
    let text = message
        .text
        .clone()
        .or_else(|| message.html.as_deref().map(crate::html::to_text))
        .unwrap_or_default();
    Draft {
        account: account.id.clone(),
        from: account.address(),
        subject: prefixed("Fwd:", &s.subject),
        body: format!("{}\n\n{header}\n{text}", signature_block(account)),
        attachments: message
            .attachments
            .iter()
            .filter(|a| !a.inline)
            .map(|a| AttachmentDraft {
                name: a.name.clone(),
                mime: a.mime.clone(),
                size: a.size,
                source: Source::Message {
                    message: s.id,
                    index: a.index,
                },
            })
            .collect(),
        kind: Kind::Forward,
        original: Some(s.id),
        ..Draft::default()
    }
}

/// An attachment from a file on disk.
pub fn attach_file(path: PathBuf) -> Result<AttachmentDraft> {
    let meta = std::fs::metadata(&path)
        .map_err(|e| Error::invalid(format!("Can't attach {}: {e}", path.display())))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "attachment".into());
    Ok(AttachmentDraft {
        mime: mime_for(&name).into(),
        name,
        size: meta.len() as usize,
        source: Source::File { path },
    })
}

pub fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "txt" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "ics" => "text/calendar",
        "json" => "application/json",
        "zip" => "application/zip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "key" => "application/x-iwork-keynote-sffkey",
        "pages" => "application/x-iwork-pages-sffpages",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "eml" => "message/rfc822",
        "asc" => "application/pgp-keys",
        _ => "application/octet-stream",
    }
}

fn mime_addresses(people: &[Address]) -> MimeAddress<'static> {
    MimeAddress::new_list(
        people
            .iter()
            .map(|a| MimeAddress::new_address(a.name.clone(), a.email.clone()))
            .collect(),
    )
}

/// The body as HTML: paragraphs, line breaks, links, and quoted lines as
/// blockquotes, in the system font.
pub fn html_of(text: &str) -> String {
    let mut out = String::from(
        "<div style=\"font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif;font-size:14px;line-height:1.45\">",
    );
    let mut in_quote = false;
    for line in text.split('\n') {
        let (quoted, content) = match line.strip_prefix('>') {
            Some(rest) => (true, rest.strip_prefix(' ').unwrap_or(rest)),
            None => (false, line),
        };
        if quoted != in_quote {
            out.push_str(if quoted {
                "<blockquote style=\"margin:0 0 0 .8ex;border-left:2px solid #ccc;padding-left:1ex;color:#666\">"
            } else {
                "</blockquote>"
            });
            in_quote = quoted;
        }
        for span in crate::html::linkify(content) {
            let text = crate::html::escape(&span.text);
            match span.link {
                Some(link) => out.push_str(&format!(
                    "<a href=\"{}\">{text}</a>",
                    crate::html::escape(&link)
                )),
                None => out.push_str(&text),
            }
        }
        out.push_str("<br>");
    }
    if in_quote {
        out.push_str("</blockquote>");
    }
    out.push_str("</div>");
    out
}

/// A built message, ready to send.
pub struct Built {
    pub raw: Vec<u8>,
    pub envelope: Envelope,
    pub message_id: String,
}

/// Builds `draft` with its attachments' bytes, which the caller read.
pub fn build(
    draft: &Draft,
    attachments: Vec<(AttachmentDraft, Vec<u8>)>,
    now: i64,
) -> Result<Built> {
    let domain = draft
        .from
        .email
        .rsplit('@')
        .next()
        .unwrap_or("monomail.local");
    let message_id = format!("{}.{}@{}", now, random_part(), domain);
    let mut builder = MessageBuilder::new()
        .from(MimeAddress::new_address(
            draft.from.name.clone(),
            draft.from.email.clone(),
        ))
        .subject(draft.subject.clone())
        .date(now)
        .message_id(message_id.clone())
        .header(
            "X-Mailer",
            mail_builder::headers::raw::Raw::new(format!("Monomail {}", crate::VERSION)),
        )
        .text_body(draft.body.clone())
        .html_body(html_of(&draft.body));
    if !draft.to.is_empty() {
        builder = builder.to(mime_addresses(&draft.to));
    }
    if !draft.cc.is_empty() {
        builder = builder.cc(mime_addresses(&draft.cc));
    }
    // Bcc stays off the message: only the envelope carries it.
    if let Some(parent) = &draft.in_reply_to {
        builder = builder.in_reply_to(parent.clone());
    }
    if !draft.references.is_empty() {
        builder = builder.references(draft.references.clone());
    }
    for (attachment, bytes) in attachments {
        builder = builder.attachment(attachment.mime.clone(), attachment.name.clone(), bytes);
    }
    let raw = builder
        .write_to_vec()
        .map_err(|e| Error::invalid(e.to_string()))?;
    Ok(Built {
        raw,
        envelope: Envelope {
            from: draft.from.email.clone(),
            to: draft.recipients().map(|a| a.email.clone()).collect(),
        },
        message_id,
    })
}

fn random_part() -> String {
    let n: u64 = rand::random();
    format!("{n:x}")
}

/// The answer to an invitation, as Calendar sends it: text for people and
/// an iTIP REPLY for their calendar.
pub fn invite_reply(
    account: &Account,
    message: &Message,
    invite: &Invite,
    answer: Answer,
    now: i64,
) -> Result<Built> {
    let organizer = invite
        .organizer
        .clone()
        .unwrap_or_else(|| message.summary.from.email.clone());
    let stamp = chrono::DateTime::from_timestamp(now, 0)
        .map(|d| d.format("%Y%m%dT%H%M%SZ").to_string())
        .unwrap_or_default();
    let ics = calendar::reply(invite, &account.email, answer, &stamp);
    let text = format!(
        "{} has {} your invitation: {}",
        account.name,
        answer.verb().to_lowercase(),
        invite.summary
    );
    let domain = account.email.rsplit('@').next().unwrap_or("monomail.local");
    let message_id = format!("{}.{}@{}", now, random_part(), domain);
    let body = MimePart::new(
        ContentType::new("multipart/alternative"),
        BodyPart::Multipart(vec![
            MimePart::new(
                ContentType::new("text/plain").attribute("charset", "utf-8"),
                BodyPart::Text(text.into()),
            ),
            MimePart::new(
                ContentType::new("text/calendar")
                    .attribute("method", "REPLY")
                    .attribute("charset", "utf-8"),
                BodyPart::Text(ics.into()),
            ),
        ]),
    );
    let raw = MessageBuilder::new()
        .from(MimeAddress::new_address(
            Some(account.name.clone()),
            account.email.clone(),
        ))
        .to(organizer.clone())
        .subject(format!("{}: {}", answer.verb(), invite.summary))
        .date(now)
        .message_id(message_id.clone())
        .body(body)
        .write_to_vec()
        .map_err(|e| Error::invalid(e.to_string()))?;
    Ok(Built {
        raw,
        envelope: Envelope {
            from: account.email.clone(),
            to: vec![organizer],
        },
        message_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accounts::{Auth, Preset};
    use crate::model::{Flags, Summary};

    fn account() -> Account {
        let (protocol, auth) = Preset::Fastmail.settings("me@x.org").unwrap();
        Account {
            id: AccountId("me".into()),
            label: "Me".into(),
            name: "Me Myself".into(),
            email: "me@x.org".into(),
            aliases: vec![Address::new(Some("Me"), "alias@x.org")],
            protocol,
            auth: if auth == Auth::Password {
                auth
            } else {
                Auth::Password
            },
            color: None,
            signature: Some("Me".into()),
            keep_days: None,
        }
    }

    fn message() -> Message {
        Message {
            summary: Summary {
                id: 9,
                account: AccountId("me".into()),
                thread: 1,
                mailbox: 1,
                from: Address::new(Some("Ann"), "ann@y.org"),
                to: vec![
                    Address::new(None, "alias@x.org"),
                    Address::new(None, "bob@z.org"),
                ],
                subject: "Plan".into(),
                snippet: String::new(),
                date: 0,
                flags: Flags::default(),
                has_attachments: true,
                labels: vec![],
                thread_count: 1,
                snoozed_until: None,
                send_at: None,
            },
            cc: vec![
                Address::new(None, "cy@w.org"),
                Address::new(None, "me@x.org"),
            ],
            bcc: vec![],
            reply_to: vec![],
            message_id: Some("m1@y.org".into()),
            in_reply_to: None,
            references: vec!["m0@y.org".into()],
            text: Some("Line one\n\nLine two".into()),
            html: None,
            attachments: vec![crate::model::Attachment {
                index: 0,
                name: "a.pdf".into(),
                mime: "application/pdf".into(),
                size: 3,
                content_id: None,
                inline: false,
            }],
            unsubscribe: None,
            security: Default::default(),
            invite: None,
        }
    }

    #[test]
    fn reply_all_skips_the_user_and_answers_as_the_alias_it_went_to() {
        let draft = reply(&account(), &message(), true);
        assert_eq!(draft.subject, "Re: Plan");
        assert_eq!(draft.to, vec![Address::new(Some("Ann"), "ann@y.org")]);
        let cc: Vec<&str> = draft.cc.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(cc, ["bob@z.org", "cy@w.org"]);
        assert_eq!(draft.from.email, "alias@x.org");
        assert_eq!(draft.references, ["m0@y.org", "m1@y.org"]);
        assert!(draft.body.contains("> Line one\n>\n> Line two"));
        assert!(draft.body.starts_with("\n\n-- \nMe"));
    }

    #[test]
    fn a_forward_carries_attachments_and_keeps_a_fwd_prefix_once() {
        let mut m = message();
        m.summary.subject = "Fwd: Plan".into();
        let draft = forward(&account(), &m);
        assert_eq!(draft.subject, "Fwd: Plan");
        assert_eq!(draft.attachments.len(), 1);
        assert!(draft.body.contains("Forwarded message"));
    }

    #[test]
    fn a_built_message_parses_back_without_its_bcc() {
        let mut draft = Draft::new(&account());
        draft.to = vec![Address::new(Some("Ann"), "ann@y.org")];
        draft.bcc = vec![Address::new(None, "secret@q.org")];
        draft.subject = "Hi".into();
        draft.body = "See https://x.org\n> quoted".into();
        draft.in_reply_to = Some("m1@y.org".into());
        let file = AttachmentDraft {
            name: "n.txt".into(),
            mime: "text/plain".into(),
            size: 2,
            source: Source::File {
                path: "n.txt".into(),
            },
        };
        let built = build(&draft, vec![(file, b"hi".to_vec())], 1_800_000_000).unwrap();
        assert_eq!(built.envelope.to, ["ann@y.org", "secret@q.org"]);
        let raw = String::from_utf8_lossy(&built.raw);
        assert!(!raw.contains("secret@q.org"));
        let parsed = crate::mime::parse(&built.raw).unwrap();
        assert_eq!(parsed.subject, "Hi");
        assert_eq!(parsed.in_reply_to.as_deref(), Some("m1@y.org"));
        assert_eq!(
            parsed.message_id.as_deref(),
            Some(built.message_id.as_str())
        );
        assert!(parsed.html.unwrap().contains("<a href=\"https://x.org\">"));
        assert_eq!(parsed.attachments[0].name, "n.txt");
    }

    #[test]
    fn drafts_say_what_stops_them_and_notice_a_missing_attachment() {
        let mut draft = Draft::new(&account());
        assert!(draft.problem().is_some());
        draft.to = vec![Address::new(None, "nope")];
        assert!(draft.problem().unwrap().contains("nope"));
        draft.to = vec![Address::new(None, "a@b.co")];
        assert!(draft.problem().is_none());
        draft.body = "I've attached the plan.\n\nOn Mon, Ann wrote:\n> attachment".into();
        assert!(draft.forgot_attachment());
        draft.body = "Thanks!\n\nOn Mon, Ann wrote:\n> see attached".into();
        assert!(!draft.forgot_attachment());
    }
}
