//! Invitations in mail: the `text/calendar` part's first event, and the
//! iTIP reply that accepts or declines it.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    /// REQUEST, CANCEL, REPLY…
    pub method: String,
    pub uid: String,
    pub summary: String,
    pub location: Option<String>,
    /// As written in the file, such as `20261210T150000Z`.
    pub start: String,
    pub end: Option<String>,
    pub organizer: Option<String>,
    pub sequence: u32,
}

/// Unfolds lines (RFC 5545 §3.1) and splits `NAME;PARAMS:VALUE`.
fn lines(text: &str) -> Vec<(String, String, String)> {
    let mut unfolded: Vec<String> = Vec::new();
    for line in text.lines() {
        match (line.strip_prefix([' ', '\t']), unfolded.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ => unfolded.push(line.to_string()),
        }
    }
    unfolded
        .into_iter()
        .filter_map(|line| {
            let (head, value) = line.split_once(':')?;
            let (name, params) = head.split_once(';').unwrap_or((head, ""));
            Some((
                name.to_ascii_uppercase(),
                params.to_string(),
                value.to_string(),
            ))
        })
        .collect()
}

fn unescape(value: &str) -> String {
    value
        .replace("\\n", "\n")
        .replace("\\N", "\n")
        .replace("\\,", ",")
        .replace("\\;", ";")
        .replace("\\\\", "\\")
}

pub fn parse(text: &str) -> Option<Invite> {
    let mut method = "PUBLISH".to_string();
    let mut in_event = false;
    let mut invite = Invite {
        method: String::new(),
        uid: String::new(),
        summary: String::new(),
        location: None,
        start: String::new(),
        end: None,
        organizer: None,
        sequence: 0,
    };
    for (name, _, value) in lines(text) {
        match name.as_str() {
            "METHOD" if !in_event => method = value.trim().to_ascii_uppercase(),
            "BEGIN" if value.eq_ignore_ascii_case("VEVENT") => in_event = true,
            "END" if value.eq_ignore_ascii_case("VEVENT") => break,
            _ if !in_event => {}
            "UID" => invite.uid = value,
            "SUMMARY" => invite.summary = unescape(&value),
            "LOCATION" => invite.location = Some(unescape(&value)).filter(|l| !l.is_empty()),
            "DTSTART" => invite.start = value,
            "DTEND" => invite.end = Some(value),
            "SEQUENCE" => invite.sequence = value.trim().parse().unwrap_or(0),
            "ORGANIZER" => {
                invite.organizer = Some(
                    value
                        .trim_start_matches("mailto:")
                        .trim_start_matches("MAILTO:")
                        .to_string(),
                )
            }
            _ => {}
        }
    }
    invite.method = method;
    (!invite.uid.is_empty() && !invite.start.is_empty()).then_some(invite)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Accept,
    Tentative,
    Decline,
}

impl Answer {
    pub fn partstat(self) -> &'static str {
        match self {
            Answer::Accept => "ACCEPTED",
            Answer::Tentative => "TENTATIVE",
            Answer::Decline => "DECLINED",
        }
    }

    pub fn verb(self) -> &'static str {
        match self {
            Answer::Accept => "Accepted",
            Answer::Tentative => "Tentatively accepted",
            Answer::Decline => "Declined",
        }
    }
}

/// The METHOD:REPLY file `attendee` sends the organizer.
pub fn reply(invite: &Invite, attendee: &str, answer: Answer, stamp: &str) -> String {
    let mut out = vec![
        "BEGIN:VCALENDAR".to_string(),
        "PRODID:-//Monomail//EN".into(),
        "VERSION:2.0".into(),
        "METHOD:REPLY".into(),
        "BEGIN:VEVENT".into(),
        format!("UID:{}", invite.uid),
        format!("DTSTAMP:{stamp}"),
        format!("DTSTART:{}", invite.start),
        format!("SEQUENCE:{}", invite.sequence),
        format!("SUMMARY:{}", invite.summary.replace(',', "\\,")),
        format!("ATTENDEE;PARTSTAT={}:mailto:{attendee}", answer.partstat()),
    ];
    if let Some(end) = &invite.end {
        out.push(format!("DTEND:{end}"));
    }
    if let Some(organizer) = &invite.organizer {
        out.push(format!("ORGANIZER:mailto:{organizer}"));
    }
    out.extend(["END:VEVENT".into(), "END:VCALENDAR".into()]);
    out.join("\r\n") + "\r\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICS: &str = "BEGIN:VCALENDAR\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:42@x\r\nSUMMARY:Plan\\, review\r\nDTSTART:20261210T150000Z\r\nDTEND:20261210T160000Z\r\nLOCATION:Room \r\n 4\r\nORGANIZER;CN=Ann:mailto:ann@x.org\r\nSEQUENCE:2\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    #[test]
    fn an_invitation_parses_and_answers() {
        let invite = parse(ICS).unwrap();
        assert_eq!(invite.method, "REQUEST");
        assert_eq!(invite.summary, "Plan, review");
        assert_eq!(invite.location.as_deref(), Some("Room 4"));
        assert_eq!(invite.organizer.as_deref(), Some("ann@x.org"));
        assert_eq!(invite.sequence, 2);
        let reply = reply(&invite, "me@y.org", Answer::Accept, "20261209T000000Z");
        assert!(reply.contains("METHOD:REPLY"));
        assert!(reply.contains("ATTENDEE;PARTSTAT=ACCEPTED:mailto:me@y.org"));
    }
}
