//! Proton's messages as the store keeps them: RFC 822 bytes. The API sends a
//! message's headers and its decrypted body and attachments apart; this puts
//! them back together, and makes a header block from a listing alone.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

/// A message as the API lists or sends it. A listing leaves out the
/// header, body and attachments.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApiMessage {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "AddressID")]
    pub address_id: String,
    #[serde(rename = "ConversationID")]
    pub conversation_id: String,
    #[serde(rename = "LabelIDs")]
    pub label_ids: Vec<String>,
    /// The Message-ID header, without its angle brackets.
    #[serde(rename = "ExternalID", deserialize_with = "text")]
    pub external_id: String,
    #[serde(deserialize_with = "text")]
    pub subject: String,
    pub sender: Option<ApiAddress>,
    pub to_list: Vec<ApiAddress>,
    #[serde(rename = "CCList")]
    pub cc_list: Vec<ApiAddress>,
    #[serde(rename = "BCCList")]
    pub bcc_list: Vec<ApiAddress>,
    pub reply_tos: Vec<ApiAddress>,
    pub time: i64,
    pub size: u64,
    #[serde(deserialize_with = "flag")]
    pub unread: bool,
    #[serde(deserialize_with = "flag")]
    pub is_replied: bool,
    #[serde(deserialize_with = "flag")]
    pub is_replied_all: bool,
    #[serde(deserialize_with = "flag")]
    pub is_forwarded: bool,
    #[serde(deserialize_with = "text")]
    pub header: String,
    #[serde(deserialize_with = "text")]
    pub body: String,
    #[serde(rename = "MIMEType", deserialize_with = "text")]
    pub mime_type: String,
    pub attachments: Vec<ApiAttachment>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApiAddress {
    #[serde(deserialize_with = "text")]
    pub name: String,
    #[serde(deserialize_with = "text")]
    pub address: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct ApiAttachment {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(deserialize_with = "text")]
    pub name: String,
    #[serde(rename = "MIMEType", deserialize_with = "text")]
    pub mime_type: String,
    #[serde(deserialize_with = "text")]
    pub disposition: String,
    /// The part's own headers, each a string or a list of them.
    pub headers: Value,
    /// Base64 key packets that open the attachment's data.
    #[serde(deserialize_with = "text")]
    pub key_packets: String,
}

impl ApiAttachment {
    fn content_id(&self) -> Option<String> {
        let headers = self.headers.as_object()?;
        let value = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-id"))?
            .1;
        let id = match value {
            Value::String(s) => s.clone(),
            Value::Array(list) => list.first()?.as_str()?.to_string(),
            _ => return None,
        };
        let id = id.trim().trim_matches(['<', '>']).to_string();
        (!id.is_empty()).then_some(id)
    }
}

/// A flag the API sends as 0 or 1, or now and then as a bool.
fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(match Value::deserialize(d)? {
        Value::Bool(b) => b,
        Value::Number(n) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    })
}

/// A string the API may send as null.
fn text<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

/// A header's value in RFC 2047 words, when it isn't plain ASCII.
fn encode_text(text: &str) -> String {
    let text = text.replace(['\r', '\n'], " ");
    if text.is_ascii() {
        return text;
    }
    // Short words, each whole characters, so none passes 75 bytes.
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in text.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut chunk));
        }
        chunk.push(c);
    }
    if !chunk.is_empty() {
        words.push(chunk);
    }
    words
        .iter()
        .map(|w| format!("=?utf-8?B?{}?=", STANDARD.encode(w)))
        .collect::<Vec<_>>()
        .join("\r\n ")
}

fn format_address(a: &ApiAddress) -> String {
    let email = a.address.trim();
    let name = a.name.trim();
    if name.is_empty() || name == email {
        return email.to_string();
    }
    let shown = if !name.is_ascii() {
        encode_text(name)
    } else if name.chars().any(|c| "()<>[]:;@\\,.\"".contains(c)) {
        format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        name.to_string()
    };
    format!("{shown} <{email}>")
}

fn date(time: i64) -> Option<String> {
    chrono::DateTime::from_timestamp(time, 0).map(|d| d.to_rfc2822())
}

/// A header block from a listing, for the list to show while the body
/// waits: ends with the blank line.
pub fn header_block(m: &ApiMessage) -> Vec<u8> {
    let mut out = String::new();
    let mut line = |name: &str, value: String| {
        if !value.is_empty() {
            out.push_str(&format!("{name}: {value}\r\n"));
        }
    };
    let list = |addresses: &[ApiAddress]| {
        addresses
            .iter()
            .filter(|a| !a.address.trim().is_empty())
            .map(format_address)
            .collect::<Vec<_>>()
            .join(",\r\n ")
    };
    line(
        "From",
        m.sender.as_ref().map(format_address).unwrap_or_default(),
    );
    line("To", list(&m.to_list));
    line("Cc", list(&m.cc_list));
    line("Bcc", list(&m.bcc_list));
    line("Reply-To", list(&m.reply_tos));
    line("Subject", encode_text(&m.subject));
    line("Date", date(m.time).unwrap_or_default());
    let id = m.external_id.trim().trim_matches(['<', '>']);
    if !id.is_empty() && !id.contains(char::is_whitespace) {
        line("Message-ID", format!("<{id}>"));
    }
    out.push_str("\r\n");
    out.into_bytes()
}

/// The message's own header, CRLF-ended, without what describes the body:
/// the body that follows brings its own.
fn outer_header(m: &ApiMessage) -> String {
    let source = if m.header.trim().is_empty() {
        String::from_utf8_lossy(&header_block(m)).into_owned()
    } else {
        m.header.clone()
    };
    let mut out = String::new();
    let mut keep = false;
    let mut has_date = false;
    for line in source.split('\n') {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            // A blank line ends a header; Proton's may carry one at its end.
            if out.is_empty() {
                continue;
            }
            break;
        }
        if line.starts_with([' ', '\t']) {
            if keep {
                out.push_str(line);
                out.push_str("\r\n");
            }
            continue;
        }
        let name = line
            .split(':')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        keep = !matches!(
            name.as_str(),
            "content-type" | "content-transfer-encoding" | "mime-version" | "content-disposition"
        ) && line.contains(':');
        has_date |= name == "date";
        if keep {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    if !has_date && let Some(date) = date(m.time) {
        out.push_str(&format!("Date: {date}\r\n"));
    }
    out
}

/// A parameter for a Content-Type or Content-Disposition, in RFC 2231 form
/// when it isn't plain ASCII.
fn param(name: &str, value: &str) -> String {
    if value.is_ascii() && !value.contains(['"', '\\', '\r', '\n']) {
        return format!("{name}=\"{value}\"");
    }
    let encoded: String = url::form_urlencoded::byte_serialize(value.as_bytes())
        .collect::<String>()
        .replace('+', "%20");
    format!("{name}*=utf-8''{encoded}")
}

fn base64_lines(data: &[u8]) -> String {
    let encoded = STANDARD.encode(data);
    let mut out = String::with_capacity(encoded.len() + encoded.len() / 38);
    for chunk in encoded.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        out.push_str("\r\n");
    }
    out
}

fn text_part(mime: &str, body: &[u8]) -> String {
    let mime = if mime.starts_with("text/") {
        mime
    } else {
        "text/html"
    };
    let charset = if std::str::from_utf8(body).is_ok() {
        "; charset=utf-8"
    } else {
        ""
    };
    format!(
        "Content-Type: {mime}{charset}\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
        base64_lines(body)
    )
}

/// The whole message: Proton's header, its decrypted body and attachments.
pub fn build(m: &ApiMessage, body: &[u8], attachments: &[(ApiAttachment, Vec<u8>)]) -> Vec<u8> {
    let mut out = outer_header(m).into_bytes();
    out.extend_from_slice(b"MIME-Version: 1.0\r\n");
    // PGP/MIME: the body is a whole MIME entity, headers and all.
    if m.mime_type.eq_ignore_ascii_case("multipart/mixed") {
        let body = String::from_utf8_lossy(body);
        let body = body.trim_start_matches(['\r', '\n']);
        out.extend_from_slice(body.as_bytes());
        return out;
    }
    if attachments.is_empty() {
        out.extend_from_slice(text_part(&m.mime_type, body).as_bytes());
        return out;
    }
    let boundary = format!(
        "monomail-{}",
        m.id.chars()
            .filter(char::is_ascii_alphanumeric)
            .take(24)
            .collect::<String>()
    );
    out.extend_from_slice(
        format!("Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n").as_bytes(),
    );
    out.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    out.extend_from_slice(text_part(&m.mime_type, body).as_bytes());
    for (attachment, data) in attachments {
        let mime = if attachment.mime_type.contains('/') {
            attachment.mime_type.as_str()
        } else {
            "application/octet-stream"
        };
        let name = if attachment.name.is_empty() {
            "attachment"
        } else {
            attachment.name.as_str()
        };
        let disposition = if attachment.disposition.eq_ignore_ascii_case("inline") {
            "inline"
        } else {
            "attachment"
        };
        let mut part = format!(
            "--{boundary}\r\nContent-Type: {mime}; {}\r\nContent-Disposition: {disposition}; {}\r\n",
            param("name", name),
            param("filename", name),
        );
        if let Some(id) = attachment.content_id() {
            part.push_str(&format!("Content-ID: <{id}>\r\n"));
        }
        part.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        part.push_str(&base64_lines(data));
        out.extend_from_slice(part.as_bytes());
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mime;
    use serde_json::json;

    fn listing() -> ApiMessage {
        serde_json::from_value(json!({
            "ID": "m1",
            "AddressID": "a1",
            "ConversationID": "c1",
            "LabelIDs": ["0", "5"],
            "ExternalID": "abc@example.com",
            "Subject": "Grüße, Jo",
            "Sender": { "Name": "Doe, Jane", "Address": "jane@example.com" },
            "ToList": [{ "Name": "", "Address": "me@proton.me" }],
            "CCList": [{ "Name": "Zoë", "Address": "zoe@example.com" }],
            "BCCList": [],
            "ReplyTos": [],
            "Time": 1700000000,
            "Size": 1234,
            "Unread": 1,
            "IsReplied": 0,
            "Header": null,
        }))
        .unwrap()
    }

    #[test]
    fn a_listing_reads_as_headers() {
        let m = listing();
        assert!(m.unread);
        let parsed = mime::parse(&header_block(&m)).unwrap();
        assert_eq!(parsed.subject, "Grüße, Jo");
        assert_eq!(parsed.from.email, "jane@example.com");
        assert_eq!(parsed.from.name.as_deref(), Some("Doe, Jane"));
        assert_eq!(parsed.cc[0].name.as_deref(), Some("Zoë"));
        assert_eq!(parsed.message_id.as_deref(), Some("abc@example.com"));
        assert_eq!(parsed.date, 1700000000);
    }

    #[test]
    fn a_message_is_rebuilt_with_its_attachments() {
        let mut m = listing();
        m.header = "Subject: Hello\r\nFrom: jane@example.com\r\nContent-Type: multipart/alternative;\r\n boundary=xyz\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n\r\n".into();
        m.mime_type = "text/html".into();
        let attachment: ApiAttachment = serde_json::from_value(json!({
            "ID": "att1",
            "Name": "résumé.pdf",
            "MIMEType": "application/pdf",
            "Disposition": "attachment",
            "Headers": { "content-id": ["<cid1>"] },
            "KeyPackets": "",
        }))
        .unwrap();
        let raw = build(
            &m,
            "<p>Hi there</p>".as_bytes(),
            &[(attachment, b"%PDF-1.4".to_vec())],
        );
        let parsed = mime::parse(&raw).unwrap();
        assert_eq!(parsed.subject, "Hello");
        assert_eq!(parsed.html.as_deref(), Some("<p>Hi there</p>"));
        assert_eq!(parsed.attachments.len(), 1);
        assert_eq!(parsed.attachments[0].name, "résumé.pdf");
        assert_eq!(mime::attachment(&raw, 0).unwrap(), b"%PDF-1.4");
        // The old multipart header is gone, continuation and all.
        assert!(!String::from_utf8_lossy(&raw).contains("boundary=xyz"));
    }

    #[test]
    fn a_pgp_mime_body_keeps_its_own_structure() {
        let mut m = listing();
        m.header = "Subject: Signed\r\nContent-Type: multipart/encrypted\r\n".into();
        m.mime_type = "multipart/mixed".into();
        let body = b"Content-Type: text/plain; charset=utf-8\r\n\r\nInside\r\n";
        let parsed = mime::parse(&build(&m, body, &[])).unwrap();
        assert_eq!(parsed.subject, "Signed");
        assert_eq!(parsed.text.as_deref().map(str::trim), Some("Inside"));
    }
}
