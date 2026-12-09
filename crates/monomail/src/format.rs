//! Dates and sizes as the list and the reader show them.

use chrono::{DateTime, Datelike, Local, TimeZone};

fn local(at: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(at, 0).single()
}

/// The list's date: the time today, the weekday this week, else the date.
pub fn short_date(at: i64, now: i64) -> String {
    let (Some(when), Some(now)) = (local(at), local(now)) else {
        return String::new();
    };
    let days = (now.date_naive() - when.date_naive()).num_days();
    if days == 0 {
        when.format("%-I:%M %p").to_string()
    } else if days == 1 {
        "Yesterday".into()
    } else if (2..7).contains(&days) {
        when.format("%A").to_string()
    } else if when.year() == now.year() {
        when.format("%b %-d").to_string()
    } else {
        when.format("%-d/%-m/%y").to_string()
    }
}

/// The reader's date: the whole of it.
pub fn long_date(at: i64) -> String {
    local(at).map_or_else(String::new, |when| {
        when.format("%a, %b %-d, %Y at %-I:%M %p").to_string()
    })
}

pub fn size(bytes: usize) -> String {
    const UNITS: [&str; 4] = ["bytes", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000. && unit < UNITS.len() - 1 {
        value /= 1000.;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else if value < 10. {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// When tomorrow morning starts, for snoozing and Send Later.
pub fn tomorrow_morning(now: i64) -> i64 {
    local(now)
        .and_then(|now| (now.date_naive() + chrono::Duration::days(1)).and_hms_opt(8, 0, 0))
        .and_then(|at| Local.from_local_datetime(&at).single())
        .map_or(now + 86_400, |at| at.timestamp())
}

/// Next Monday at 8 AM.
pub fn next_week(now: i64) -> i64 {
    local(now)
        .and_then(|now| {
            let ahead = 7 - i64::from(now.weekday().num_days_from_monday());
            (now.date_naive() + chrono::Duration::days(ahead)).and_hms_opt(8, 0, 0)
        })
        .and_then(|at| Local.from_local_datetime(&at).single())
        .map_or(now + 7 * 86_400, |at| at.timestamp())
}

/// The initials in an avatar.
pub fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '@' || c == '.')
        .filter(|w| w.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let first = |w: &str| {
        w.chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_default()
    };
    match words.as_slice() {
        [] => "?".into(),
        [one] => first(one),
        [a, .., b] if !name.contains('@') => format!("{}{}", first(a), first(b)),
        [a, ..] => first(a),
    }
}

/// A steady color for a person, from their address.
pub fn avatar_hue(email: &str) -> f32 {
    let hash = email
        .bytes()
        .fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    (hash % 360) as f32 / 360.
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_of_names_and_addresses() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("ada@example.com"), "A");
        assert_eq!(initials(""), "?");
        assert_eq!(initials("Grace"), "G");
    }

    #[test]
    fn sizes_read_like_finder() {
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(1_500), "1.5 KB");
        assert_eq!(size(23_000_000), "23 MB");
    }
}
