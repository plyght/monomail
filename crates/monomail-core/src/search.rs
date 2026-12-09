//! The search field's language, as Gmail and Proton write it:
//! `from:ann subject:"q3 plan" has:attachment is:unread after:2026-01-01 budget`.
//! Words left over search subjects, people and bodies.

use crate::model::Role;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Query {
    /// Words and quoted phrases matched anywhere.
    pub words: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub has_attachment: bool,
    pub unread: Option<bool>,
    pub starred: Option<bool>,
    /// A mailbox's role or name: `in:sent`, `in:Receipts`.
    pub mailbox: Option<String>,
    pub label: Option<String>,
    /// Seconds since the epoch.
    pub after: Option<i64>,
    pub before: Option<i64>,
    /// Bytes.
    pub larger: Option<u64>,
    pub smaller: Option<u64>,
    pub account: Option<String>,
    /// An attachment's name or kind: `filename:pdf`.
    pub filename: Option<String>,
}

impl Query {
    pub fn is_empty(&self) -> bool {
        self == &Query::default()
    }

    /// Whether it asks for a mailbox that's hidden from other searches.
    pub fn role(&self) -> Option<Role> {
        self.mailbox.as_deref().and_then(Role::parse)
    }
}

/// Splits on spaces outside quotes, keeping `key:"quoted value"` whole.
fn terms(text: &str) -> Vec<String> {
    let (mut out, mut current, mut quoted) = (Vec::new(), String::new(), false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// `2026-03-01`, `2026/3/1`, or a count of days ago with `d`: `7d`.
pub fn parse_date(text: &str, now: i64) -> Option<i64> {
    if let Some(days) = text.strip_suffix('d').and_then(|d| d.parse::<i64>().ok()) {
        return Some(now - days * 86_400);
    }
    let parts: Vec<&str> = text.split(['-', '/']).collect();
    let [y, m, d] = parts.as_slice() else {
        return None;
    };
    let date = chrono::NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)?;
    Some(date.and_hms_opt(0, 0, 0)?.and_utc().timestamp())
}

/// `5M`, `200k`, `1g`, or bytes.
fn parse_size(text: &str) -> Option<u64> {
    let lower = text.to_ascii_lowercase();
    let lower = lower.trim_end_matches('b');
    let (number, unit) = match lower.char_indices().last()? {
        (i, 'k') => (&lower[..i], 1 << 10),
        (i, 'm') => (&lower[..i], 1 << 20),
        (i, 'g') => (&lower[..i], 1 << 30),
        _ => (lower, 1),
    };
    number.parse::<f64>().ok().map(|n| (n * unit as f64) as u64)
}

/// Reads a query. A key it doesn't know, or a value that doesn't parse,
/// stays a word, so nothing typed is ever dropped.
pub fn parse(text: &str, now: i64) -> Query {
    let mut q = Query::default();
    for term in terms(text) {
        let Some((key, value)) = term.split_once(':').filter(|(_, v)| !v.is_empty()) else {
            q.words.push(term);
            continue;
        };
        let value = value.to_string();
        let ok = match key.to_ascii_lowercase().as_str() {
            "from" => {
                q.from.push(value);
                true
            }
            "to" | "cc" => {
                q.to.push(value);
                true
            }
            "subject" => {
                q.subject.push(value);
                true
            }
            "has" => match value.to_ascii_lowercase().as_str() {
                "attachment" | "attachments" => {
                    q.has_attachment = true;
                    true
                }
                "star" | "flag" => {
                    q.starred = Some(true);
                    true
                }
                _ => false,
            },
            "is" => match value.to_ascii_lowercase().as_str() {
                "unread" => {
                    q.unread = Some(true);
                    true
                }
                "read" => {
                    q.unread = Some(false);
                    true
                }
                "starred" | "flagged" => {
                    q.starred = Some(true);
                    true
                }
                "unstarred" => {
                    q.starred = Some(false);
                    true
                }
                _ => false,
            },
            "in" => {
                q.mailbox = Some(value);
                true
            }
            "label" => {
                q.label = Some(value);
                true
            }
            "after" | "since" | "newer" => {
                parse_date(&value, now).map(|d| q.after = Some(d)).is_some()
            }
            "before" | "older" => parse_date(&value, now)
                .map(|d| q.before = Some(d))
                .is_some(),
            "larger" | "size" => parse_size(&value).map(|s| q.larger = Some(s)).is_some(),
            "smaller" => parse_size(&value).map(|s| q.smaller = Some(s)).is_some(),
            "account" => {
                q.account = Some(value);
                true
            }
            "filename" => {
                q.filename = Some(value);
                q.has_attachment = true;
                true
            }
            _ => false,
        };
        if !ok {
            q.words.push(term);
        }
    }
    q
}

/// The words as an FTS5 query: each a quoted prefix, all required.
pub fn fts(words: &[String]) -> Option<String> {
    let parts: Vec<String> = words
        .iter()
        .map(|w| w.replace('"', ""))
        .filter(|w| !w.trim().is_empty())
        .map(|w| {
            if w.contains(char::is_whitespace) {
                format!("\"{w}\"")
            } else {
                format!("\"{w}\"*")
            }
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_values_and_words_are_read() {
        let q = parse(
            r#"from:ann subject:"q3 plan" has:attachment is:unread after:2026-01-02 larger:2M budget "two words" nope:x"#,
            0,
        );
        assert_eq!(q.from, ["ann"]);
        assert_eq!(q.subject, ["q3 plan"]);
        assert!(q.has_attachment);
        assert_eq!(q.unread, Some(true));
        assert_eq!(q.after, Some(1_767_312_000));
        assert_eq!(q.larger, Some(2 << 20));
        assert_eq!(q.words, ["budget", "two words", "nope:x"]);
        assert_eq!(
            fts(&q.words).unwrap(),
            "\"budget\"* AND \"two words\" AND \"nope:x\"*"
        );
    }

    #[test]
    fn a_bad_value_stays_a_word() {
        let q = parse("before:soon in:sent", 0);
        assert_eq!(q.words, ["before:soon"]);
        assert_eq!(q.role(), Some(Role::Sent));
        assert_eq!(parse("after:7d", 700_000).after, Some(700_000 - 7 * 86_400));
    }
}
