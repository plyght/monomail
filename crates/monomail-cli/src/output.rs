//! How results look: for people (aligned, colored, relative dates), for
//! `grep` and `awk` (`--plain`, one record a line, tab-separated), and for
//! agents (`--json`, JSON Lines for lists).

use chrono::{Datelike, Local, TimeZone, Utc};
use monomail_core::config::DateStyle;
use serde::Serialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Human,
    Plain,
    Json,
}

/// ANSI styles, or none at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub color: bool,
}

impl Style {
    fn paint(self, code: &str, text: &str) -> String {
        if self.color && !text.is_empty() {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    pub fn red(self, text: &str) -> String {
        self.paint("31", text)
    }

    pub fn green(self, text: &str) -> String {
        self.paint("32", text)
    }

    pub fn yellow(self, text: &str) -> String {
        self.paint("33", text)
    }

    pub fn blue(self, text: &str) -> String {
        self.paint("34", text)
    }

    pub fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }
}

/// Prints one value as JSON on a line: a whole reply, or one row of a list
/// as JSON Lines.
pub fn json_line<T: Serialize>(value: &T) {
    match serde_json::to_string(value) {
        Ok(text) => println!("{text}"),
        Err(e) => eprintln!("mm: couldn't write JSON: {e}"),
    }
}

/// Text from a message, safe to print: no escape sequences or other
/// control characters that could restyle or rewrite the terminal. Newlines
/// and tabs stay only when `multiline`.
pub fn clean(text: &str, multiline: bool) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' if multiline => Some('\n'),
            '\t' if multiline => Some('\t'),
            '\r' if multiline => None,
            '\n' | '\t' | '\r' => Some(' '),
            c if c.is_control() => None,
            // Bidirectional overrides can make text read as something else.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c => Some(c),
        })
        .collect()
}

/// A field for `--plain`: one line, no tabs.
pub fn field(text: &str) -> String {
    clean(text, false)
}

/// Columns a character takes in a terminal: two for wide East Asian
/// characters and emoji, none for combining marks.
fn char_width(c: char) -> usize {
    let u = c as u32;
    if c.is_control()
        || (0x300..=0x36f).contains(&u)
        || (0x200b..=0x200f).contains(&u)
        || u == 0xfe0f
    {
        return 0;
    }
    let wide = (0x1100..=0x115f).contains(&u)
        || (0x2e80..=0xa4cf).contains(&u)
        || (0xac00..=0xd7a3).contains(&u)
        || (0xf900..=0xfaff).contains(&u)
        || (0xfe30..=0xfe4f).contains(&u)
        || (0xff00..=0xff60).contains(&u)
        || (0xffe0..=0xffe6).contains(&u)
        || (0x1f300..=0x1f64f).contains(&u)
        || (0x1f900..=0x1f9ff).contains(&u)
        || (0x20000..=0x3fffd).contains(&u);
    if wide { 2 } else { 1 }
}

pub fn width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// At most `max` columns, ending in `…` when cut.
pub fn truncate(text: &str, max: usize) -> String {
    if width(text) <= max {
        return text.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = char_width(c);
        if used + w > max - 1 {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Exactly `columns` wide: cut, or padded with spaces.
pub fn fit(text: &str, columns: usize) -> String {
    let cut = truncate(text, columns);
    let pad = columns.saturating_sub(width(&cut));
    format!("{cut}{}", " ".repeat(pad))
}

/// RFC 3339 in UTC: what `--json` prints for every time.
pub fn iso(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
        .unwrap_or_default()
}

/// A time for people, in the style the config asks for.
pub fn date(ts: i64, style: DateStyle, now: i64) -> String {
    let Some(at) = Local.timestamp_opt(ts, 0).single() else {
        return String::new();
    };
    match style {
        DateStyle::Iso => iso(ts),
        DateStyle::Absolute => at.format("%Y-%m-%d %H:%M").to_string(),
        DateStyle::Relative => relative(ts, now),
    }
}

/// `just now`, `5m ago`, `3h ago`, `yesterday`, `Mon`, `Dec 3`, `2024-12-03`;
/// and for times ahead: `in 5m`, `in 3h`, `tomorrow 08:00`, `Mon 09:00`.
pub fn relative(ts: i64, now: i64) -> String {
    let (Some(at), Some(today)) = (
        Local.timestamp_opt(ts, 0).single(),
        Local.timestamp_opt(now, 0).single(),
    ) else {
        return String::new();
    };
    let ago = now - ts;
    let days = (today.date_naive() - at.date_naive()).num_days();
    if ago >= 0 {
        if ago < 60 {
            "just now".into()
        } else if ago < 3600 {
            format!("{}m ago", ago / 60)
        } else if days == 0 {
            format!("{}h ago", ago / 3600)
        } else if days == 1 {
            "yesterday".into()
        } else if days < 7 {
            at.format("%a").to_string()
        } else if at.year() == today.year() {
            at.format("%b %-d").to_string()
        } else {
            at.format("%Y-%m-%d").to_string()
        }
    } else {
        let ahead = -ago;
        if ahead < 3600 {
            format!("in {}m", (ahead + 59) / 60)
        } else if days == 0 {
            format!("in {}h", ahead / 3600)
        } else if days == -1 {
            at.format("tomorrow %H:%M").to_string()
        } else if days > -7 {
            at.format("%a %H:%M").to_string()
        } else {
            at.format("%b %-d %H:%M").to_string()
        }
    }
}

/// `532 B`, `12 KB`, `3.4 MB`.
pub fn size(bytes: usize) -> String {
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} B")
    } else if b < 1024.0 * 1024.0 {
        format!("{:.0} KB", b / 1024.0)
    } else if b < 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} MB", b / 1024.0 / 1024.0)
    } else {
        format!("{:.1} GB", b / 1024.0 / 1024.0 / 1024.0)
    }
}

/// `1 conversation`, `3 conversations`.
pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A table for people: a dim header, then columns padded to the widest
/// cell. Cells may hold ANSI styles; widths are measured without them.
pub fn table(style: Style, header: &[&str], rows: &[Vec<String>]) -> String {
    let columns = header.len();
    let mut widths: Vec<usize> = header.iter().map(|h| width(h)).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate().take(columns) {
            widths[i] = widths[i].max(width(&strip_ansi(cell)));
        }
    }
    let line = |cells: Vec<String>| -> String {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                let pad = widths[i].saturating_sub(width(&strip_ansi(cell)));
                out.push_str(cell);
                out.push_str(&" ".repeat(pad + 2));
            }
        }
        out.trim_end().to_string()
    };
    let mut out = style.dim(&line(header.iter().map(|h| h.to_string()).collect()));
    out.push('\n');
    for row in rows {
        out.push_str(&line(row.clone()));
        out.push('\n');
    }
    out
}

/// Text without ANSI escape sequences, for measuring.
pub fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_from_mail_cannot_drive_the_terminal() {
        assert_eq!(clean("hi\x1b[2Jthere\u{202e}", false), "hi[2Jthere");
        assert_eq!(clean("a\tb\nc", false), "a b c");
        assert_eq!(clean("a\r\nb", true), "a\nb");
    }

    #[test]
    fn widths_count_wide_characters_twice() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width("日本"), 4);
        assert_eq!(truncate("hello world", 6), "hello…");
        assert_eq!(truncate("日本語", 4), "日…");
        assert_eq!(fit("ab", 4), "ab  ");
        assert_eq!(fit("abcdef", 4), "abc…");
    }

    #[test]
    fn tables_align_styled_cells() {
        let style = Style { color: true };
        let out = table(
            style,
            &["ID", "NAME"],
            &[
                vec![style.bold("1"), "Inbox".into()],
                vec!["200".into(), "Receipts".into()],
            ],
        );
        let plain = strip_ansi(&out);
        assert_eq!(plain, "ID   NAME\n1    Inbox\n200  Receipts\n");
    }

    #[test]
    fn dates_read_relative_to_now() {
        let now = Local
            .with_ymd_and_hms(2026, 12, 9, 15, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(relative(now - 30, now), "just now");
        assert_eq!(relative(now - 300, now), "5m ago");
        assert_eq!(relative(now - 3 * 3600, now), "3h ago");
        assert_eq!(relative(now - 86_400, now), "yesterday");
        assert_eq!(relative(now + 120, now), "in 2m");
        let year_ago = Local
            .with_ymd_and_hms(2025, 3, 1, 9, 0, 0)
            .unwrap()
            .timestamp();
        assert_eq!(relative(year_ago, now), "2025-03-01");
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(size(2048), "2 KB");
        assert_eq!(count(1, "message", "messages"), "1 message");
    }
}
