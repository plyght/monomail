//! Reading a raw RFC 5322 message into what the store and the reader use.

use crate::calendar::{self, Invite};
use crate::model::{Address, Attachment, Security, Unsubscribe};
use mail_parser::{HeaderValue, MessageParser, MimeHeaders, PartType};

/// Everything the store and the reader take from a raw message.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parsed {
    pub subject: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub reply_to: Vec<Address>,
    /// Seconds since the epoch; 0 when the message has no Date.
    pub date: i64,
    pub message_id: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    pub unsubscribe: Option<Unsubscribe>,
    pub security: Security,
    pub invite: Option<Invite>,
    /// The List-Id, for rules and muting.
    pub list_id: Option<String>,
}

impl Parsed {
    /// A line of the body for the list, without quotes or signatures.
    pub fn snippet(&self) -> String {
        let text = match (&self.text, &self.html) {
            (Some(text), _) if !text.trim().is_empty() => text.clone(),
            (_, Some(html)) => crate::html::to_text(html),
            _ => String::new(),
        };
        snippet_of(&text)
    }

    pub fn has_attachments(&self) -> bool {
        self.attachments.iter().any(|a| !a.inline)
    }
}

/// The first 200 characters of `text`, on one line, skipping quoted lines.
pub fn snippet_of(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('>') || line == "--" {
            if line == "--" {
                break;
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
        if out.chars().count() >= 200 {
            break;
        }
    }
    out.chars().take(200).collect()
}

fn addresses(value: Option<&mail_parser::Address>) -> Vec<Address> {
    value
        .map(|list| {
            list.iter()
                .filter_map(|a| Some(Address::new(a.name(), a.address()?)))
                .collect()
        })
        .unwrap_or_default()
}

fn ids(value: &HeaderValue) -> Vec<String> {
    match value {
        HeaderValue::Text(id) => vec![id.to_string()],
        HeaderValue::TextList(ids) => ids.iter().map(|id| id.to_string()).collect(),
        _ => Vec::new(),
    }
}

/// The URLs in a List-Unsubscribe header, preferring one-click.
fn unsubscribe(message: &mail_parser::Message) -> Option<Unsubscribe> {
    let urls: Vec<String> = match message.list_unsubscribe() {
        HeaderValue::Address(list) => list
            .iter()
            .filter_map(|a| a.address().map(String::from))
            .collect(),
        HeaderValue::Text(text) => vec![text.to_string()],
        HeaderValue::TextList(list) => list.iter().map(|t| t.to_string()).collect(),
        _ => message
            .header_raw("List-Unsubscribe")
            .map(|raw| {
                raw.split(',')
                    .map(|u| u.trim().trim_matches(['<', '>']).to_string())
                    .collect()
            })
            .unwrap_or_default(),
    };
    let one_click = message
        .header_raw("List-Unsubscribe-Post")
        .is_some_and(|v| v.contains("One-Click"));
    let web = urls
        .iter()
        .find(|u| u.starts_with("https:") || u.starts_with("http:"));
    if let Some(web) = web {
        return Some(if one_click {
            Unsubscribe::OneClick(web.clone())
        } else {
            Unsubscribe::Web(web.clone())
        });
    }
    urls.iter()
        .find(|u| u.starts_with("mailto:"))
        .map(|u| Unsubscribe::Mail(u.clone()))
}

pub fn parse(raw: &[u8]) -> Option<Parsed> {
    let message = MessageParser::default().parse(raw)?;
    let mut parsed = Parsed {
        subject: message.subject().unwrap_or("").trim().to_string(),
        from: addresses(message.from())
            .into_iter()
            .next()
            .unwrap_or_default(),
        to: addresses(message.to()),
        cc: addresses(message.cc()),
        bcc: addresses(message.bcc()),
        reply_to: addresses(message.reply_to()),
        date: message.date().map_or(0, |d| d.to_timestamp()),
        message_id: message.message_id().map(String::from),
        in_reply_to: ids(message.in_reply_to()).into_iter().next(),
        references: ids(message.references()),
        text: message
            .body_text(0)
            .filter(|_| message.text_body_count() > 0)
            .map(|t| t.into_owned()),
        html: message
            .body_html(0)
            .filter(|_| message.html_body_count() > 0)
            .map(|t| t.into_owned()),
        unsubscribe: unsubscribe(&message),
        list_id: message
            .list_id()
            .as_text()
            .map(|id| id.trim_matches(['<', '>']).to_string()),
        ..Parsed::default()
    };
    // mail-parser converts a lone HTML body to text for body_text and the
    // other way round; keep only what the message really holds.
    if parsed.html.is_some()
        && message
            .text_part(0)
            .is_some_and(|p| p.content_type().and_then(|c| c.subtype()) == Some("html"))
    {
        parsed.text = None;
    }
    if parsed.text.is_some()
        && message
            .html_part(0)
            .is_some_and(|p| p.content_type().and_then(|c| c.subtype()) != Some("html"))
    {
        parsed.html = None;
    }
    for (index, part) in message.attachments().enumerate() {
        let ctype = part.content_type();
        let mime = ctype
            .map_or("application/octet-stream".to_string(), |c| {
                format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream"))
            })
            .to_ascii_lowercase();
        if (mime == "text/calendar" || mime == "application/ics")
            && let Some(text) = part
                .text_contents()
                .map(String::from)
                .or_else(|| String::from_utf8(part.contents().to_vec()).ok())
        {
            parsed.invite = calendar::parse(&text);
            // The invitation card stands for it; a named .ics file stays.
            if parsed.invite.is_some() && part.attachment_name().is_none() {
                continue;
            }
        }
        if mime == "application/pgp-encrypted" {
            parsed.security.encrypted = true;
        }
        if mime == "application/pgp-signature" {
            parsed.security.signed = true;
            continue;
        }
        let inline = part.content_disposition().is_some_and(|d| d.is_inline())
            && part.content_id().is_some();
        let name = part
            .attachment_name()
            .map(String::from)
            .or_else(|| {
                matches!(part.body, PartType::Message(_)).then(|| "message.eml".to_string())
            })
            .unwrap_or_else(|| format!("attachment-{}", index + 1));
        parsed.attachments.push(Attachment {
            index,
            name,
            mime,
            size: part.len(),
            content_id: part
                .content_id()
                .map(|id| id.trim_matches(['<', '>']).to_string()),
            inline,
        });
    }
    if let Some(text) = &parsed.text
        && text.contains("-----BEGIN PGP MESSAGE-----")
    {
        parsed.security.encrypted = true;
    }
    if let Some(text) = &parsed.text
        && text.contains("-----BEGIN PGP SIGNED MESSAGE-----")
    {
        parsed.security.signed = true;
    }
    Some(parsed)
}

/// The bytes of the attachment at `index`, as [`Parsed::attachments`] counts
/// them.
pub fn attachment(raw: &[u8], index: usize) -> Option<Vec<u8>> {
    let message = MessageParser::default().parse(raw)?;
    let part = message.attachments().nth(index)?;
    Some(match &part.body {
        PartType::Message(inner) => inner.raw_message().to_vec(),
        _ => part.contents().to_vec(),
    })
}

/// The attachment whose Content-ID is `cid`, for an HTML body's `cid:` image.
pub fn inline_by_cid(raw: &[u8], cid: &str) -> Option<(String, Vec<u8>)> {
    let message = MessageParser::default().parse(raw)?;
    let cid = cid.trim_matches(['<', '>']);
    message.attachments().find_map(|part| {
        (part.content_id()?.trim_matches(['<', '>']) == cid).then(|| {
            let mime = part
                .content_type()
                .map_or("application/octet-stream".into(), |c| {
                    format!("{}/{}", c.ctype(), c.subtype().unwrap_or("octet-stream"))
                });
            (mime, part.contents().to_vec())
        })
    })
}

/// The headers only: what a list needs before the body arrives.
pub fn parse_headers(raw: &[u8]) -> Option<Parsed> {
    parse(raw)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const PLAIN: &[u8] = b"From: Ann Lee <ann@example.com>\r\n\
To: me@example.org, \"Doe, Jo\" <jo@example.net>\r\n\
Subject: Lunch?\r\n\
Date: Tue, 1 Dec 2026 10:00:00 +0000\r\n\
Message-ID: <a1@example.com>\r\n\
In-Reply-To: <a0@example.com>\r\n\
References: <z@example.com> <a0@example.com>\r\n\
List-Unsubscribe: <mailto:leave@example.com>, <https://example.com/u?x=1>\r\n\
List-Unsubscribe-Post: List-Unsubscribe=One-Click\r\n\
\r\n\
Are you free at noon?\r\n\
\r\n\
> earlier text\r\n\
-- \r\n\
Ann\r\n";

    #[test]
    fn a_plain_message_parses_its_headers_and_snippet() {
        let p = parse(PLAIN).unwrap();
        assert_eq!(p.subject, "Lunch?");
        assert_eq!(p.from, Address::new(Some("Ann Lee"), "ann@example.com"));
        assert_eq!(p.to.len(), 2);
        assert_eq!(p.to[1].name.as_deref(), Some("Doe, Jo"));
        assert_eq!(p.message_id.as_deref(), Some("a1@example.com"));
        assert_eq!(p.in_reply_to.as_deref(), Some("a0@example.com"));
        assert_eq!(p.references, vec!["z@example.com", "a0@example.com"]);
        assert_eq!(p.date, 1_796_119_200);
        assert_eq!(p.snippet(), "Are you free at noon?");
        assert!(p.html.is_none());
        assert_eq!(
            p.unsubscribe,
            Some(Unsubscribe::OneClick("https://example.com/u?x=1".into()))
        );
    }

    #[test]
    fn attachments_are_listed_and_read() {
        let raw = mail_builder::MessageBuilder::new()
            .from(("Ann", "ann@example.com"))
            .to("me@example.org")
            .subject("Files")
            .text_body("See attached")
            .html_body("<p>See <b>attached</b></p>")
            .attachment("text/plain", "notes.txt", b"hello".as_slice())
            .write_to_vec()
            .unwrap();
        let p = parse(&raw).unwrap();
        assert_eq!(p.text.as_deref().map(str::trim), Some("See attached"));
        assert!(p.html.as_deref().unwrap().contains("<b>attached</b>"));
        assert_eq!(p.attachments.len(), 1);
        assert_eq!(p.attachments[0].name, "notes.txt");
        assert!(p.has_attachments());
        assert_eq!(attachment(&raw, 0).unwrap(), b"hello");
    }
}
