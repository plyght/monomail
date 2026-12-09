//! Times as people type them, for `snooze --until` and `send --at`:
//! `2h`, `in 3 days`, `tonight`, `tomorrow`, `monday 9am`, `next week`,
//! `weekend`, `17:30`, `dec 24 6pm`, `2026-12-24 18:00`.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, NaiveTime, TimeZone, Weekday};

/// Mornings start at 8, as the app's Snooze Until Tomorrow does.
const MORNING: u32 = 8;
const EVENING: u32 = 20;

/// Reads `text` as a time after `now` (seconds since 1970), in local time.
pub fn parse(text: &str, now: i64) -> Result<i64, String> {
    let now_local = Local
        .timestamp_opt(now, 0)
        .single()
        .ok_or("the clock is out of range")?;
    let lower = text.trim().to_lowercase();
    if lower.is_empty() {
        return Err(help(text));
    }
    if let Some(seconds) = lower.strip_prefix('@').and_then(|s| s.parse::<i64>().ok()) {
        return future(seconds, now, text);
    }
    if let Some(span) = duration(&lower) {
        return Ok(now + span);
    }
    let at = moment(&lower, now_local).ok_or_else(|| help(text))?;
    future(at, now, text)
}

fn future(at: i64, now: i64, text: &str) -> Result<i64, String> {
    if at <= now {
        Err(format!("\"{text}\" has already passed"))
    } else {
        Ok(at)
    }
}

fn help(text: &str) -> String {
    format!(
        "can't read \"{text}\" as a time; try 2h, tomorrow, monday 9am, next week, 17:30 or 2026-12-24 18:00"
    )
}

/// `2h`, `90m`, `1d12h`, `in 3 days`, `+45 minutes`, as seconds.
fn duration(text: &str) -> Option<i64> {
    let text = text.strip_prefix("in ").unwrap_or(text);
    let text = text.strip_prefix('+').unwrap_or(text).trim();
    let mut total = 0i64;
    let mut number = String::new();
    let mut unit = String::new();
    let mut parts = 0;
    let mut flush = |number: &mut String, unit: &mut String| -> Option<()> {
        let n: i64 = if number.is_empty() {
            match unit.as_str() {
                "an" | "a" => return Some(()),
                _ => return None,
            }
        } else {
            number.parse().ok()?
        };
        let seconds = match unit.as_str() {
            "s" | "sec" | "secs" | "second" | "seconds" => 1,
            "m" | "min" | "mins" | "minute" | "minutes" => 60,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
            "d" | "day" | "days" => 86_400,
            "w" | "wk" | "week" | "weeks" => 7 * 86_400,
            _ => return None,
        };
        total += n * seconds;
        number.clear();
        unit.clear();
        Some(())
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    // "an hour", "a day"
    let joined = match words.as_slice() {
        ["an" | "a", rest] => format!("1{rest}"),
        _ => words.join(""),
    };
    for c in joined.chars() {
        if c.is_ascii_digit() {
            if !unit.is_empty() {
                flush(&mut number, &mut unit)?;
                parts += 1;
            }
            number.push(c);
        } else if c.is_ascii_alphabetic() {
            if number.is_empty() {
                return None;
            }
            unit.push(c);
        } else {
            return None;
        }
    }
    if number.is_empty() || unit.is_empty() {
        return None;
    }
    flush(&mut number, &mut unit)?;
    parts += 1;
    (parts > 0 && total > 0).then_some(total)
}

/// A date with an optional time, or a time with an optional date.
fn moment(text: &str, now: DateTime<Local>) -> Option<i64> {
    let today = now.date_naive();
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty() && !matches!(*w, "at" | "on" | "this"))
        .collect();
    // ISO: 2026-12-24T18:00
    let words: Vec<String> = words
        .iter()
        .flat_map(|w| match w.split_once('t') {
            Some((d, t)) if date_iso(d).is_some() && clock(t).is_some() => {
                vec![d.to_string(), t.to_string()]
            }
            _ => vec![w.to_string()],
        })
        .collect();
    let mut date: Option<NaiveDate> = None;
    let mut time: Option<NaiveTime> = None;
    let mut default_hour = MORNING;
    let mut i = 0;
    while i < words.len() {
        let word = words[i].as_str();
        let next = words.get(i + 1).map(String::as_str);
        let mut used = 1;
        if let Some(t) = clock(word) {
            time = Some(t);
        } else if let (Some(t), true) = (
            next.and_then(|n| clock(&format!("{word}{n}"))),
            next.is_some_and(|n| matches!(n, "am" | "pm")),
        ) {
            // "9 am"
            time = Some(t);
            used = 2;
        } else if date.is_some() {
            return None;
        } else {
            date = Some(match word {
                "today" => today,
                "tonight" => {
                    default_hour = EVENING;
                    today
                }
                "tomorrow" | "tmrw" | "tmr" => today + Duration::days(1),
                "weekend" => next_weekday(today, Weekday::Sat),
                "next" => {
                    used = 2;
                    match next? {
                        "week" => next_weekday(today, Weekday::Mon),
                        "weekend" => next_weekday(today, Weekday::Sat),
                        "month" => {
                            let first = today.with_day(1)?;
                            first.checked_add_months(chrono::Months::new(1))?
                        }
                        day => next_weekday(today, weekday(day)?),
                    }
                }
                word => {
                    if let Some(day) = weekday(word) {
                        next_weekday(today, day)
                    } else if let Some(d) = date_iso(word) {
                        d
                    } else if let Some((d, n)) = month_day(word, next, today) {
                        used = n;
                        d
                    } else {
                        return None;
                    }
                }
            });
        }
        i += used;
    }
    let (date, time) = match (date, time) {
        (None, None) => return None,
        (Some(d), Some(t)) => (d, t),
        (Some(d), None) => (d, NaiveTime::from_hms_opt(default_hour, 0, 0)?),
        // A time alone is today's, or tomorrow's once it has passed.
        (None, Some(t)) => {
            let at = local(today, t)?;
            if at > now.timestamp() {
                return Some(at);
            }
            (today + Duration::days(1), t)
        }
    };
    local(date, time)
}

fn local(date: NaiveDate, time: NaiveTime) -> Option<i64> {
    let naive = date.and_time(time);
    Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|at| at.timestamp())
}

/// The next `day` after `today`, never today itself.
fn next_weekday(today: NaiveDate, day: Weekday) -> NaiveDate {
    let ahead =
        (7 + day.num_days_from_monday() as i64 - today.weekday().num_days_from_monday() as i64) % 7;
    today + Duration::days(if ahead == 0 { 7 } else { ahead })
}

fn weekday(word: &str) -> Option<Weekday> {
    Some(match word {
        "mon" | "monday" => Weekday::Mon,
        "tue" | "tues" | "tuesday" => Weekday::Tue,
        "wed" | "wednesday" => Weekday::Wed,
        "thu" | "thur" | "thurs" | "thursday" => Weekday::Thu,
        "fri" | "friday" => Weekday::Fri,
        "sat" | "saturday" => Weekday::Sat,
        "sun" | "sunday" => Weekday::Sun,
        _ => return None,
    })
}

/// `9am`, `9:30`, `9.30pm`, `17:30`, `noon`, `midnight`.
fn clock(word: &str) -> Option<NaiveTime> {
    match word {
        "noon" | "midday" => return NaiveTime::from_hms_opt(12, 0, 0),
        "midnight" => return NaiveTime::from_hms_opt(0, 0, 0),
        "morning" => return NaiveTime::from_hms_opt(MORNING, 0, 0),
        "evening" => return NaiveTime::from_hms_opt(EVENING - 2, 0, 0),
        _ => {}
    }
    let (body, half) = if let Some(b) = word.strip_suffix("am") {
        (b, Some(false))
    } else if let Some(b) = word.strip_suffix("pm") {
        (b, Some(true))
    } else {
        (word, None)
    };
    let (h, m) = match body.split_once([':', '.']) {
        Some((h, m)) => (h, m),
        // A bare number is a time only with am or pm: "9" alone is nothing.
        None if half.is_some() => (body, "0"),
        None => return None,
    };
    if h.is_empty() || m.len() > 2 || m.is_empty() {
        return None;
    }
    let mut hour: u32 = h.parse().ok()?;
    let minute: u32 = m.parse().ok()?;
    match half {
        Some(pm) => {
            if !(1..=12).contains(&hour) {
                return None;
            }
            hour %= 12;
            if pm {
                hour += 12;
            }
        }
        None if hour > 23 => return None,
        None => {}
    }
    NaiveTime::from_hms_opt(hour, minute, 0)
}

/// `2026-12-24` or `2026/12/24`.
fn date_iso(word: &str) -> Option<NaiveDate> {
    let parts: Vec<&str> = word.split(['-', '/']).collect();
    let [y, m, d] = parts.as_slice() else {
        return None;
    };
    if y.len() != 4 {
        return None;
    }
    NaiveDate::from_ymd_opt(y.parse().ok()?, m.parse().ok()?, d.parse().ok()?)
}

/// `dec 24`, `24 dec`, `december 24th`: this year's, or next year's once
/// it has passed. Returns the date and how many words it took.
fn month_day(word: &str, next: Option<&str>, today: NaiveDate) -> Option<(NaiveDate, usize)> {
    let day_of = |w: &str| -> Option<u32> {
        w.trim_end_matches(|c: char| c.is_ascii_alphabetic())
            .parse()
            .ok()
            .filter(|d| (1..=31).contains(d))
    };
    let (month, day) = match (month(word), next) {
        (Some(m), Some(n)) => (m, day_of(n)?),
        (None, Some(n)) => (month(n)?, day_of(word)?),
        _ => return None,
    };
    let this_year = NaiveDate::from_ymd_opt(today.year(), month, day)?;
    let date = if this_year < today {
        NaiveDate::from_ymd_opt(today.year() + 1, month, day)?
    } else {
        this_year
    };
    Some((date, 2))
}

fn month(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    if word.len() < 3 {
        return None;
    }
    MONTHS
        .iter()
        .position(|m| word.starts_with(m))
        .map(|i| i as u32 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Wednesday 9 December 2026, 15:00 local.
    fn now() -> i64 {
        Local
            .with_ymd_and_hms(2026, 12, 9, 15, 0, 0)
            .unwrap()
            .timestamp()
    }

    fn at(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> i64 {
        Local
            .with_ymd_and_hms(y, mo, d, h, mi, 0)
            .unwrap()
            .timestamp()
    }

    #[test]
    fn spans_count_from_now() {
        let now = now();
        assert_eq!(parse("2h", now), Ok(now + 7200));
        assert_eq!(parse("in 3 days", now), Ok(now + 3 * 86_400));
        assert_eq!(parse("1h30m", now), Ok(now + 5400));
        assert_eq!(parse("+45 minutes", now), Ok(now + 2700));
        assert_eq!(parse("an hour", now), Ok(now + 3600));
        assert_eq!(parse("1w", now), Ok(now + 7 * 86_400));
    }

    #[test]
    fn days_and_times_read_as_people_say_them() {
        let now = now();
        assert_eq!(parse("tomorrow", now), Ok(at(2026, 12, 10, 8, 0)));
        assert_eq!(parse("tomorrow 9:30am", now), Ok(at(2026, 12, 10, 9, 30)));
        assert_eq!(parse("tonight", now), Ok(at(2026, 12, 9, 20, 0)));
        assert_eq!(parse("monday 9am", now), Ok(at(2026, 12, 14, 9, 0)));
        assert_eq!(parse("Monday at 9 am", now), Ok(at(2026, 12, 14, 9, 0)));
        assert_eq!(parse("wednesday", now), Ok(at(2026, 12, 16, 8, 0)));
        assert_eq!(parse("next week", now), Ok(at(2026, 12, 14, 8, 0)));
        assert_eq!(parse("weekend", now), Ok(at(2026, 12, 12, 8, 0)));
        assert_eq!(parse("17:30", now), Ok(at(2026, 12, 9, 17, 30)));
        assert_eq!(parse("9am", now), Ok(at(2026, 12, 10, 9, 0)));
        assert_eq!(parse("dec 24 6pm", now), Ok(at(2026, 12, 24, 18, 0)));
        assert_eq!(parse("24 dec", now), Ok(at(2026, 12, 24, 8, 0)));
        assert_eq!(parse("jan 2", now), Ok(at(2027, 1, 2, 8, 0)));
        assert_eq!(parse("2026-12-24 18:00", now), Ok(at(2026, 12, 24, 18, 0)));
        assert_eq!(parse("2026-12-24T18:00", now), Ok(at(2026, 12, 24, 18, 0)));
        assert_eq!(parse("next month", now), Ok(at(2027, 1, 1, 8, 0)));
    }

    #[test]
    fn nonsense_and_the_past_are_refused() {
        let now = now();
        assert!(parse("soonish", now).unwrap_err().contains("can't read"));
        assert!(parse("2020-01-01", now).unwrap_err().contains("passed"));
        assert!(parse("25:00", now).is_err());
        assert!(parse("tomorrow tomorrow", now).is_err());
        assert!(parse("", now).is_err());
        assert!(parse("0h", now).is_err());
    }
}
